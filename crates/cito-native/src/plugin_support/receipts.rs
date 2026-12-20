use super::{now_ms, Result};
use serde_json::{json, Value};

pub const MAX_WAKE_RECEIPTS: usize = 128;
const WAKE_RESERVATION_TTL_MS: u64 = 1_800_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeReceipt {
    InFlight,
    Confirmed,
}

impl WakeReceipt {
    fn from_bool(confirmed: bool) -> Self {
        if confirmed {
            Self::Confirmed
        } else {
            Self::InFlight
        }
    }

    fn from_label(label: &Value) -> Option<Self> {
        match label.as_str()? {
            "in_flight" => Some(Self::InFlight),
            "confirmed" => Some(Self::Confirmed),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::InFlight => "in_flight",
            Self::Confirmed => "confirmed",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum StoredWakeReceipt {
    // Legacy reservations have no timestamp; their age cannot be inferred.
    InFlight(Option<u64>),
    Confirmed,
}

impl StoredWakeReceipt {
    fn decode(status: WakeReceipt, reserved_at: Option<&Value>) -> Option<Self> {
        match (status, reserved_at) {
            (WakeReceipt::InFlight, Some(at)) => Some(Self::InFlight(Some(at.as_u64()?))),
            (WakeReceipt::InFlight, None) => Some(Self::InFlight(None)),
            (WakeReceipt::Confirmed, None) => Some(Self::Confirmed),
            (WakeReceipt::Confirmed, Some(_)) => None,
        }
    }

    fn status(self) -> WakeReceipt {
        match self {
            Self::InFlight(_) => WakeReceipt::InFlight,
            Self::Confirmed => WakeReceipt::Confirmed,
        }
    }

    fn reserved_at(self) -> Option<u64> {
        match self {
            Self::InFlight(at) => at,
            Self::Confirmed => None,
        }
    }

    fn is_stale(self, now: u64) -> bool {
        self.reserved_at()
            .is_some_and(|at| now.saturating_sub(at) > WAKE_RESERVATION_TTL_MS)
    }
}

// Only confirmed receipts are evicted for rollback. Stale reservations expire
// independently and aren't restored by a rejected submission.
#[derive(Debug, PartialEq, Eq)]
pub struct EvictedWakeReceipt {
    index: usize,
    id: String,
}

/// Insertion-ordered receipts. Callers own locking, persistence, and submission.
#[derive(Clone, Debug, Default)]
pub struct WakeReceiptLedger {
    entries: Vec<(String, StoredWakeReceipt)>,
}

impl WakeReceiptLedger {
    pub fn lookup(&self, batch_id: &str) -> Option<WakeReceipt> {
        self.lookup_at(batch_id, now_ms())
    }

    fn lookup_at(&self, batch_id: &str, now: u64) -> Option<WakeReceipt> {
        self.entries
            .iter()
            .find(|(id, receipt)| id == batch_id && !receipt.is_stale(now))
            .map(|(_, receipt)| receipt.status())
    }

    /// Reserve a new ID after reclaiming stale entries. Use `lookup` to handle replays first.
    /// `ledger_name` names the ledger in diagnostics (e.g. "Sample wake receipt ledger").
    pub fn reserve(
        &mut self,
        batch_id: &str,
        ledger_name: &str,
    ) -> Result<Option<EvictedWakeReceipt>> {
        self.reserve_at(batch_id, ledger_name, now_ms())
    }

    fn reserve_at(
        &mut self,
        batch_id: &str,
        ledger_name: &str,
        now: u64,
    ) -> Result<Option<EvictedWakeReceipt>> {
        if self.lookup_at(batch_id, now).is_some() {
            return Err(format!("{ledger_name} already contains this batch"));
        }
        self.entries.retain(|(_, receipt)| !receipt.is_stale(now));
        let evicted = if self.entries.len() == MAX_WAKE_RECEIPTS {
            let index = self
                .entries
                .iter()
                .position(|(_, receipt)| matches!(receipt, StoredWakeReceipt::Confirmed))
                .ok_or_else(|| format!("{ledger_name} is full of unconfirmed sends"))?;
            let (id, _) = self.entries.remove(index);
            Some(EvictedWakeReceipt { index, id })
        } else {
            None
        };
        self.entries
            .push((batch_id.to_owned(), StoredWakeReceipt::InFlight(Some(now))));
        Ok(evicted)
    }

    /// Return whether the reservation exists; confirming it again is harmless.
    pub fn confirm(&mut self, batch_id: &str) -> bool {
        let Some((_, receipt)) = self.entries.iter_mut().find(|(id, _)| id == batch_id) else {
            return false;
        };
        *receipt = StoredWakeReceipt::Confirmed;
        true
    }

    /// Undo an in-flight reservation only when submission is known not to have happened.
    /// If reloaded before rollback, restore the evicted receipt only if still absent.
    pub fn rollback(&mut self, batch_id: &str, evicted: Option<EvictedWakeReceipt>) -> bool {
        let Some(index) = self
            .entries
            .iter()
            .position(|(id, receipt)| id == batch_id && receipt.status() == WakeReceipt::InFlight)
        else {
            return false;
        };
        self.entries.remove(index);
        if let Some(EvictedWakeReceipt { index, id }) = evicted {
            if !self.entries.iter().any(|(existing, _)| *existing == id) {
                self.entries.insert(
                    index.min(self.entries.len()),
                    (id, StoredWakeReceipt::Confirmed),
                );
            }
        }
        true
    }

    fn from_entries<'a>(
        entries: impl ExactSizeIterator<Item = Option<(&'a str, StoredWakeReceipt)>>,
    ) -> Option<Self> {
        if entries.len() > MAX_WAKE_RECEIPTS {
            return None;
        }
        let mut ledger = Self {
            entries: Vec::with_capacity(entries.len()),
        };
        for entry in entries {
            let (id, receipt) = entry?;
            if ledger.entries.iter().any(|(existing, _)| existing == id) {
                return None;
            }
            ledger.entries.push((id.to_owned(), receipt));
        }
        Some(ledger)
    }

    fn from_rows(value: &Value, decode: impl Fn(&Value) -> Option<WakeReceipt>) -> Option<Self> {
        Self::from_entries(value.as_array()?.iter().map(|row| {
            let (id, status, reserved_at) = match row.as_array()?.as_slice() {
                [id, status] => (id, status, None),
                [id, status, reserved_at] => (id, status, Some(reserved_at)),
                _ => return None,
            };
            Some((
                id.as_str()?,
                StoredWakeReceipt::decode(decode(status)?, reserved_at)?,
            ))
        }))
    }

    fn to_rows(&self, encode: impl Fn(WakeReceipt) -> Value) -> Value {
        self.entries
            .iter()
            .map(|(id, receipt)| {
                let status = encode(receipt.status());
                match receipt.reserved_at() {
                    Some(at) => json!([id, status, at]),
                    None => json!([id, status]),
                }
            })
            .collect()
    }

    /// Decode string-status rows with an optional reservation timestamp in milliseconds.
    /// A missing/null field is empty.
    pub fn from_string_rows(value: &Value) -> Option<Self> {
        if value.is_null() {
            return Some(Self::default());
        }
        Self::from_rows(value, WakeReceipt::from_label)
    }

    pub fn to_string_rows(&self) -> Value {
        self.to_rows(|receipt| json!(receipt.label()))
    }

    /// Decode boolean-status rows with an optional reservation timestamp in milliseconds.
    /// The caller handles a missing file separately.
    pub fn from_bool_rows(value: &Value) -> Option<Self> {
        Self::from_rows(value, |receipt| {
            receipt.as_bool().map(WakeReceipt::from_bool)
        })
    }

    pub fn to_bool_rows(&self) -> Value {
        self.to_rows(|receipt| json!(receipt == WakeReceipt::Confirmed))
    }

    /// Decode a status map paired with its explicit insertion order.
    pub fn from_ordered_object(value: &Value) -> Option<Self> {
        let order = value["batch_order"].as_array()?;
        let receipts = value["batches"].as_object()?;
        if order.len() != receipts.len() {
            return None;
        }
        Self::from_entries(order.iter().map(|id| {
            let id = id.as_str()?;
            let receipt = receipts.get(id)?;
            let (status, reserved_at) = match receipt.as_array() {
                Some(parts) => {
                    let [status, reserved_at] = parts.as_slice() else {
                        return None;
                    };
                    (status, Some(reserved_at))
                }
                None => (receipt, None),
            };
            Some((
                id,
                StoredWakeReceipt::decode(WakeReceipt::from_label(status)?, reserved_at)?,
            ))
        }))
    }

    /// Replace only receipt fields, preserving the surrounding application state.
    pub fn write_ordered_object(&self, object: &mut serde_json::Map<String, Value>) {
        object.insert(
            "batch_order".into(),
            self.entries.iter().map(|(id, _)| json!(id)).collect(),
        );
        object.insert(
            "batches".into(),
            Value::Object(
                self.entries
                    .iter()
                    .map(|(id, receipt)| {
                        let status = receipt.status().label();
                        let value = match receipt.reserved_at() {
                            Some(at) => json!([status, at]),
                            None => json!(status),
                        };
                        (id.clone(), value)
                    })
                    .collect(),
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_receipt_reservation_evicts_oldest_confirmed_and_rollback_restores_order() -> Result<()>
    {
        let name = "Sample wake receipt ledger";
        let mut ledger = WakeReceiptLedger::default();
        for i in 0..MAX_WAKE_RECEIPTS {
            assert_eq!(ledger.reserve(&i.to_string(), name)?, None);
        }
        assert!(ledger.confirm("9"));
        assert!(ledger.confirm("3"));
        assert!(!ledger.confirm("missing"));
        let before = ledger.to_string_rows();
        assert!(ledger.reserve("3", name).is_err());
        assert_eq!(ledger.to_string_rows(), before);

        let evicted = ledger.reserve("new", name)?;
        assert_eq!(
            evicted,
            Some(EvictedWakeReceipt {
                index: 3,
                id: "3".into()
            })
        );
        assert_eq!(ledger.lookup("0"), Some(WakeReceipt::InFlight));
        assert_eq!(ledger.lookup("3"), None);
        assert_eq!(ledger.lookup("9"), Some(WakeReceipt::Confirmed));
        assert_eq!(ledger.lookup("new"), Some(WakeReceipt::InFlight));
        let mut reloaded = WakeReceiptLedger::from_string_rows(&ledger.to_string_rows()).unwrap();
        assert!(reloaded.rollback("new", evicted));
        assert_eq!(reloaded.to_string_rows(), before);
        assert!(!reloaded.rollback("3", None));
        assert!(!reloaded.rollback("new", None));
        assert_eq!(reloaded.to_string_rows(), before);
        Ok(())
    }

    #[test]
    fn wake_receipt_reservation_fails_closed_with_only_unconfirmed_sends() -> Result<()> {
        let name = "Sample wake receipt ledger";
        let mut ledger = WakeReceiptLedger::default();
        for i in 0..MAX_WAKE_RECEIPTS {
            assert_eq!(ledger.reserve(&i.to_string(), name)?, None);
        }
        let before = ledger.to_bool_rows();
        assert_eq!(before.as_array().unwrap().len(), 128);
        assert_eq!(
            ledger.reserve("new", name).unwrap_err(),
            "Sample wake receipt ledger is full of unconfirmed sends"
        );
        assert_eq!(ledger.to_bool_rows(), before);
        assert!(ledger.rollback("0", None));
        assert_eq!(ledger.reserve("new", name)?, None);
        assert!(ledger.confirm("new"));
        assert!(ledger.confirm("new"));
        assert_eq!(ledger.lookup("new"), Some(WakeReceipt::Confirmed));
        Ok(())
    }

    #[test]
    fn wake_receipt_legacy_formats_round_trip_without_changing_order_ids_or_other_fields() {
        // Fixtures emitted by the pre-timestamp version of the ledger.
        let strings = serde_json::from_str(r#"[[" z ","in_flight"],["a","confirmed"]]"#).unwrap();
        let flags = serde_json::from_str(r#"[[" z ",false],["a",true]]"#).unwrap();
        let mut ordered = json!({"batch_order":[" z ","a"],"batches":{"a":"confirmed"," z ":"in_flight"},"revision":120,"extra":{"nested":true}});
        for ledger in [
            WakeReceiptLedger::from_string_rows(&strings),
            WakeReceiptLedger::from_bool_rows(&flags),
            WakeReceiptLedger::from_ordered_object(&ordered),
        ] {
            let ledger = ledger.unwrap();
            assert_eq!(
                ledger.lookup_at(" z ", u64::MAX),
                Some(WakeReceipt::InFlight)
            );
            assert_eq!(ledger.lookup("a"), Some(WakeReceipt::Confirmed));
            assert_eq!(ledger.to_string_rows(), strings);
            assert_eq!(ledger.to_bool_rows(), flags);
            let mut object = ordered.as_object().unwrap().clone();
            object.remove("batch_order");
            object.remove("batches");
            ledger.write_ordered_object(&mut object);
            assert_eq!(Value::Object(object), ordered);
        }
        let mut ledger = WakeReceiptLedger::from_ordered_object(&ordered).unwrap();
        assert!(ledger.confirm(" z "));
        ledger.write_ordered_object(ordered.as_object_mut().unwrap());
        assert_eq!(ordered["batches"][" z "], "confirmed");
        assert_eq!(ordered["batch_order"], json!([" z ", "a"]));
        assert_eq!(ordered["revision"], 120);
        assert_eq!(ordered["extra"], json!({"nested":true}));
    }

    #[test]
    fn wake_receipt_reservation_reclaims_stale_entries_after_reload() -> Result<()> {
        let name = "Sample wake receipt ledger";
        let now = 2_000_000;
        let cutoff = now - 1_800_000;
        let mut ledger = WakeReceiptLedger::default();
        assert_eq!(ledger.reserve_at("confirmed", name, cutoff - 1)?, None);
        assert!(ledger.confirm("confirmed"));
        assert_eq!(ledger.reserve_at("stale", name, cutoff - 1)?, None);
        assert_eq!(ledger.reserve_at("boundary", name, cutoff)?, None);
        for i in 3..MAX_WAKE_RECEIPTS {
            assert_eq!(ledger.reserve_at(&i.to_string(), name, cutoff + 1)?, None);
        }
        let mut object = serde_json::Map::new();
        ledger.write_ordered_object(&mut object);
        for reloaded in [
            WakeReceiptLedger::from_string_rows(&ledger.to_string_rows()),
            WakeReceiptLedger::from_bool_rows(&ledger.to_bool_rows()),
            WakeReceiptLedger::from_ordered_object(&Value::Object(object)),
        ] {
            let mut reloaded = reloaded.unwrap();
            assert_eq!(reloaded.lookup_at("stale", now), None);
            assert_eq!(reloaded.lookup_at("stale", 0), Some(WakeReceipt::InFlight));
            assert_eq!(
                reloaded.lookup_at("boundary", now),
                Some(WakeReceipt::InFlight)
            );
            assert!(reloaded.reserve_at("boundary", name, now).is_err());
            assert_eq!(reloaded.reserve_at("new", name, now)?, None);
            assert_eq!(
                reloaded.lookup_at("confirmed", now),
                Some(WakeReceipt::Confirmed)
            );
            assert!(reloaded.rollback("new", None));
            assert!(!reloaded.confirm("stale"));
            assert_eq!(reloaded.reserve_at("stale", name, now)?, None);
            assert_eq!(
                reloaded.lookup_at("stale", now),
                Some(WakeReceipt::InFlight)
            );
        }
        assert_eq!(ledger.reserve_at("stale", name, now)?, None);
        assert_eq!(ledger.lookup_at("stale", now), Some(WakeReceipt::InFlight));
        Ok(())
    }

    #[test]
    fn wake_receipt_formats_reject_invalid_or_oversized_ledgers() {
        assert_eq!(
            WakeReceiptLedger::from_string_rows(&Value::Null)
                .unwrap()
                .to_string_rows(),
            json!([])
        );
        assert!(WakeReceiptLedger::from_bool_rows(&Value::Null).is_none());
        assert!(WakeReceiptLedger::from_string_rows(&json!([["a", false]])).is_none());
        assert!(WakeReceiptLedger::from_string_rows(&json!([["a", "unknown"]])).is_none());
        assert!(WakeReceiptLedger::from_bool_rows(&json!([["a", false], ["a", true]])).is_none());
        assert!(WakeReceiptLedger::from_bool_rows(&json!([["a", false, -1]])).is_none());
        assert!(WakeReceiptLedger::from_bool_rows(&json!([["a", true, 1]])).is_none());
        assert!(
            WakeReceiptLedger::from_bool_rows(&json!([["a", false, 0], ["a", true]])).is_none()
        );
        let oversized = (0..=MAX_WAKE_RECEIPTS)
            .map(|id| json!([id.to_string(), false]))
            .collect::<Value>();
        assert!(WakeReceiptLedger::from_bool_rows(&oversized).is_none());
        for object in [
            json!({"batch_order":["b"],"batches":{"a":"in_flight"}}),
            json!({"batch_order":["a","a"],"batches":{"a":"confirmed","b":"in_flight"}}),
            json!({"batch_order":[],"batches":{"a":"in_flight"}}),
            json!({"batch_order":["a"],"batches":{"a":true}}),
        ] {
            assert!(
                WakeReceiptLedger::from_ordered_object(&object).is_none(),
                "{object}"
            );
        }
    }
}
