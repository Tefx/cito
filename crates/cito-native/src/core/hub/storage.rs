//! Hub schema, transactional upgrades, reset and periodic retention.
use super::*;

const DELIVERY_MSG_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS hub_channel_delivery_msgs(plugin_id TEXT NOT NULL,principal_id TEXT NOT NULL,external_msg_id TEXT NOT NULL,signal_id TEXT NOT NULL,from_listener_id TEXT NOT NULL,seq INTEGER NOT NULL,PRIMARY KEY(plugin_id,principal_id,external_msg_id,seq,signal_id))";
pub(super) const ACK_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

// Lookup and retention must group quotes by the same external coordinates.
pub(super) const EXTERNAL_BINDINGS: &str =
    "SELECT plugin_id,principal_id,owner_user,enabled,remote_ingress,
    json_extract(config,'$._external_chat_id') AS chat,
    json_extract(config,'$._external_user_id') AS user
    FROM (SELECT plugin_id,principal_id,owner_user,enabled,remote_ingress,
                 CASE WHEN json_valid(user_config_json) THEN user_config_json END AS config
          FROM hub_human_channels)";

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS hub_meta(key TEXT PRIMARY KEY,int_val INTEGER NOT NULL DEFAULT 0,json_val TEXT);
CREATE TABLE IF NOT EXISTS hub_kv(key TEXT PRIMARY KEY,revision INTEGER NOT NULL,created_ms INTEGER NOT NULL,value BLOB NOT NULL,principal_id TEXT,scope TEXT);
CREATE TABLE IF NOT EXISTS hub_signals(seq INTEGER PRIMARY KEY AUTOINCREMENT,subject TEXT NOT NULL,msg_id TEXT UNIQUE,signal_id TEXT,created_ms INTEGER NOT NULL,sender_principal_id TEXT,data BLOB NOT NULL,claimed_by_channel TEXT,claim_until_ms INTEGER,acked_at_ms INTEGER,remote_ingress INTEGER DEFAULT NULL,delivery_hint TEXT,scoped_reply_intent BLOB,scoped_reply_recipient TEXT);
CREATE TABLE IF NOT EXISTS hub_reply_grants(signal_id TEXT NOT NULL,parent_seq INTEGER NOT NULL,sender_node_id TEXT NOT NULL,sender_principal_id TEXT NOT NULL,sender_generation INTEGER,recipient_principal_id TEXT NOT NULL,created_ms INTEGER NOT NULL,expires_at_ms INTEGER NOT NULL,PRIMARY KEY(signal_id,parent_seq));
CREATE INDEX IF NOT EXISTS idx_hub_reply_grants_recipient ON hub_reply_grants(signal_id,sender_node_id,recipient_principal_id,expires_at_ms);
CREATE INDEX IF NOT EXISTS idx_hub_reply_grants_sender ON hub_reply_grants(sender_principal_id,created_ms DESC,parent_seq DESC);
CREATE INDEX IF NOT EXISTS idx_hub_reply_grants_expiry ON hub_reply_grants(expires_at_ms);
CREATE TABLE IF NOT EXISTS hub_ack_tombstones(seq INTEGER PRIMARY KEY,subject TEXT NOT NULL,signal_id TEXT NOT NULL,sender_principal_id TEXT,acked_at_ms INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS idx_hub_ack_tombstones_expiry ON hub_ack_tombstones(acked_at_ms);
CREATE TABLE IF NOT EXISTS hub_plugin_services(plugin_id TEXT PRIMARY KEY,config_json TEXT NOT NULL DEFAULT '{}',service_state_json TEXT NOT NULL DEFAULT '{}',updated_ms INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS hub_human_channels(principal_id TEXT NOT NULL,plugin_id TEXT NOT NULL,owner_user TEXT NOT NULL DEFAULT 'local',enabled INTEGER NOT NULL DEFAULT 1,user_config_json TEXT NOT NULL DEFAULT '{}',display_label TEXT,last_delivered_seq INTEGER NOT NULL DEFAULT 0,updated_ms INTEGER NOT NULL DEFAULT 0,remote_ingress INTEGER DEFAULT NULL,PRIMARY KEY(principal_id,plugin_id));
CREATE TABLE IF NOT EXISTS hub_channel_deliveries(plugin_id TEXT NOT NULL,principal_id TEXT NOT NULL,signal_id TEXT NOT NULL,seq INTEGER NOT NULL,status TEXT NOT NULL,external_msg_id TEXT,from_listener_id TEXT,delivered_ms INTEGER NOT NULL,reservation_id TEXT,attempts INTEGER NOT NULL DEFAULT 0,next_retry_ms INTEGER NOT NULL DEFAULT 0,last_error TEXT,outcome_ms INTEGER,PRIMARY KEY(plugin_id,principal_id,seq,signal_id));
CREATE TABLE IF NOT EXISTS hub_pairing_codes(code TEXT PRIMARY KEY,plugin_id TEXT NOT NULL,principal_id TEXT NOT NULL,owner_user TEXT NOT NULL,instruction TEXT,created_ms INTEGER NOT NULL,expires_ms INTEGER NOT NULL,consumed_ms INTEGER,remote_ingress INTEGER DEFAULT NULL);
CREATE TABLE IF NOT EXISTS hub_audit_log(id INTEGER PRIMARY KEY AUTOINCREMENT,ts_ms INTEGER NOT NULL,principal_id TEXT NOT NULL,action TEXT NOT NULL,target_id TEXT NOT NULL,detail_json TEXT);
CREATE TABLE IF NOT EXISTS hub_processed_replies(plugin_id TEXT NOT NULL,update_id TEXT NOT NULL,processed_at_ms INTEGER NOT NULL,PRIMARY KEY(plugin_id,update_id));
CREATE TABLE IF NOT EXISTS hub_consumers(name TEXT PRIMARY KEY,stream TEXT NOT NULL,filter_subject TEXT,start_seq INTEGER NOT NULL,cursor_seq INTEGER NOT NULL,principal_id TEXT);
CREATE TABLE IF NOT EXISTS hub_event_subscriptions(subscription_id TEXT PRIMARY KEY,principal_id TEXT NOT NULL,node_id TEXT NOT NULL,binding_generation INTEGER NOT NULL,callback_url TEXT NOT NULL,event_name TEXT NOT NULL,arguments_json TEXT NOT NULL,secret_b64 TEXT NOT NULL,delivery_mode TEXT NOT NULL,status TEXT NOT NULL,expires_at_ms INTEGER NOT NULL,created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,consecutive_failures INTEGER NOT NULL DEFAULT 0,credential_epoch INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS idx_event_node ON hub_event_subscriptions(node_id,binding_generation);
CREATE INDEX IF NOT EXISTS idx_event_principal ON hub_event_subscriptions(principal_id);
CREATE TABLE IF NOT EXISTS hub_event_deliveries(subscription_id TEXT NOT NULL REFERENCES hub_event_subscriptions(subscription_id) ON DELETE CASCADE,signal_id TEXT NOT NULL,event_id TEXT NOT NULL UNIQUE,status TEXT NOT NULL,attempts INTEGER NOT NULL DEFAULT 0,next_retry_ms INTEGER NOT NULL DEFAULT 0,last_status INTEGER,last_error TEXT,created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,PRIMARY KEY(subscription_id,signal_id));
CREATE INDEX IF NOT EXISTS idx_event_due ON hub_event_deliveries(next_retry_ms) WHERE status IN ('pending','in_flight');
CREATE TABLE IF NOT EXISTS hub_consumer_acks(name TEXT NOT NULL,seq INTEGER NOT NULL,PRIMARY KEY(name,seq));
CREATE TABLE IF NOT EXISTS hub_management_policy(principal_id TEXT PRIMARY KEY,policy TEXT NOT NULL CHECK(policy IN ('off','ask','allow')));
CREATE TABLE IF NOT EXISTS hub_device_control(principal_id TEXT NOT NULL,host_id TEXT NOT NULL,device_incarnation TEXT,desired_auto_listen INTEGER,desired_revision INTEGER NOT NULL DEFAULT 0,stop_all_revision INTEGER NOT NULL DEFAULT 0,enrollment_cutoff INTEGER,reported_auto_listen INTEGER,applied_revision INTEGER NOT NULL DEFAULT 0,attempted_revision INTEGER NOT NULL DEFAULT 0,last_error TEXT,supports_remote_management INTEGER NOT NULL DEFAULT 0,custom_host_name TEXT,PRIMARY KEY(principal_id,host_id));
CREATE TABLE IF NOT EXISTS hub_node_control(principal_id TEXT NOT NULL,listener_id TEXT NOT NULL,title TEXT,scope TEXT,revision INTEGER NOT NULL,PRIMARY KEY(principal_id,listener_id));
CREATE TABLE IF NOT EXISTS hub_attachment_control(principal_id TEXT NOT NULL,harness TEXT NOT NULL,session_id TEXT NOT NULL,host_id TEXT NOT NULL,stop_revision INTEGER,listen_mode TEXT,revision INTEGER NOT NULL,PRIMARY KEY(principal_id,harness,session_id,host_id));
CREATE TABLE IF NOT EXISTS hub_retired_attachment_owners(principal_id TEXT NOT NULL,harness TEXT NOT NULL,session_id TEXT NOT NULL,host_id TEXT NOT NULL,owner_token_hash TEXT NOT NULL,PRIMARY KEY(principal_id,harness,session_id,host_id,owner_token_hash));
CREATE TABLE IF NOT EXISTS hub_cloud_bindings(principal_id TEXT NOT NULL,listener_id TEXT NOT NULL,proof_hash TEXT NOT NULL,generation INTEGER NOT NULL,PRIMARY KEY(principal_id,listener_id));
CREATE TABLE IF NOT EXISTS hub_session_grants(principal_id TEXT NOT NULL,incarnation TEXT NOT NULL,granted_ms INTEGER NOT NULL,PRIMARY KEY(principal_id,incarnation));
CREATE TABLE IF NOT EXISTS hub_management_approvals(approval_id TEXT PRIMARY KEY,principal_id TEXT NOT NULL,incarnation TEXT NOT NULL,idempotency_key TEXT NOT NULL,command TEXT NOT NULL,target TEXT NOT NULL,receipt TEXT NOT NULL,expires_at_ms INTEGER NOT NULL,retain_until_ms INTEGER NOT NULL,decision_status TEXT NOT NULL,execution_status TEXT NOT NULL,grant_status TEXT NOT NULL,control_revision INTEGER,UNIQUE(principal_id,incarnation,idempotency_key));
CREATE TABLE IF NOT EXISTS hub_approval_cards(approval_id TEXT NOT NULL REFERENCES hub_management_approvals(approval_id) ON DELETE CASCADE,plugin_id TEXT NOT NULL,card_id TEXT NOT NULL,binding_stamp TEXT NOT NULL,sent INTEGER NOT NULL DEFAULT 0,notified INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(approval_id,plugin_id));
CREATE TABLE IF NOT EXISTS hub_approval_updates(plugin_id TEXT NOT NULL,update_id TEXT NOT NULL,retain_until_ms INTEGER NOT NULL,PRIMARY KEY(plugin_id,update_id));
";

impl HubEngine {
    pub(super) fn clear_tables(db: &Database) -> Result<(), String> {
        db.transaction(|db| {
            for table in [
                "hub_approval_updates",
                "hub_approval_cards",
                "hub_management_approvals",
                "hub_session_grants",
                "hub_cloud_bindings",
                "hub_retired_attachment_owners",
                "hub_attachment_control",
                "hub_node_control",
                "hub_device_control",
                "hub_management_policy",
                "hub_event_deliveries",
                "hub_event_subscriptions",
                "hub_channel_delivery_msgs",
                "hub_channel_deliveries",
                "hub_consumer_acks",
                "hub_consumers",
                "hub_signals",
                "hub_ack_tombstones",
                "hub_reply_grants",
                "hub_processed_replies",
                "hub_audit_log",
                "hub_pairing_codes",
                "hub_human_channels",
                "hub_plugin_services",
                "hub_kv",
            ] {
                db.execute(&format!("DELETE FROM {table}"), &[])?;
            }
            Ok(())
        })
    }
    pub(super) fn open_database(data_dir: &Path) -> Result<Database, String> {
        std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
        std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        let path = data_dir.join("hub.sqlite");
        let db = Database::open(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
        db.transaction(|c|{
            let event_columns = c.query("PRAGMA table_info(hub_event_subscriptions)", &[])?;
            let has_event_column = |name: &str| event_columns.iter().any(|r| r["name"] == name);
            let migrate_events = has_event_column("canonical_key");
            if migrate_events {
                // Keep foreign keys enabled. Move the referencing table with its parent,
                // then recreate both from the same definitions used for a fresh Hub.
                c.execute("ALTER TABLE hub_event_subscriptions RENAME TO old_subscriptions;
                    ALTER TABLE hub_event_deliveries RENAME TO old_deliveries;
                    DROP INDEX IF EXISTS idx_event_node; DROP INDEX IF EXISTS idx_event_principal; DROP INDEX IF EXISTS idx_event_due", &[])?;
            }
            let backfill_acks = one(c, "SELECT 1 FROM sqlite_master WHERE type='table' AND name='hub_ack_tombstones'", &[])?.is_none();
            c.execute(SCHEMA, &[])?;
            if migrate_events {
                let mut subscriptions = String::from("subscription_id,principal_id,node_id,binding_generation,callback_url,event_name,arguments_json,secret_b64,delivery_mode,status,expires_at_ms,created_at_ms,updated_at_ms");
                for column in ["consecutive_failures", "credential_epoch"] {
                    if has_event_column(column) {
                        subscriptions.push(',');
                        subscriptions.push_str(column);
                    }
                }
                let deliveries = "subscription_id,signal_id,event_id,status,attempts,next_retry_ms,last_status,last_error,created_at_ms,updated_at_ms";
                c.execute(&format!("INSERT INTO hub_event_subscriptions({subscriptions}) SELECT {subscriptions} FROM old_subscriptions;
                    INSERT INTO hub_event_deliveries({deliveries}) SELECT {deliveries} FROM old_deliveries;
                    DROP TABLE old_deliveries; DROP TABLE old_subscriptions"), &[])?;
            }
            // Keep the legacy initial_human_scope column for rollback writers. New
            // pairings use the active Hub's default at redemption, not a saved scope.
            // bot_username is also retained for old pairing receipts and writers;
            // the service's canonical label lives in service_state_json.
            for(table,column,ty)in [("hub_signals","remote_ingress","INTEGER DEFAULT NULL"),("hub_human_channels","remote_ingress","INTEGER DEFAULT NULL"),("hub_pairing_codes","remote_ingress","INTEGER DEFAULT NULL"),("hub_signals","signal_id","TEXT"),("hub_signals","claimed_by_channel","TEXT"),("hub_signals","claim_until_ms","INTEGER"),("hub_signals","acked_at_ms","INTEGER"),("hub_pairing_codes","initial_human_scope","TEXT NOT NULL DEFAULT 'self'"),("hub_pairing_codes","instruction","TEXT"),("hub_pairing_codes","pairing_command","TEXT"),("hub_pairing_codes","pairing_url","TEXT"),("hub_pairing_codes","bot_username","TEXT"),("hub_pairing_codes","redemption_json","TEXT"),("hub_human_channels","delivery_verified_ms","INTEGER"),("hub_human_channels","binding_generation","INTEGER NOT NULL DEFAULT 0"),("hub_channel_deliveries","reservation_id","TEXT"),("hub_channel_deliveries","attempts","INTEGER NOT NULL DEFAULT 0"),("hub_channel_deliveries","next_retry_ms","INTEGER NOT NULL DEFAULT 0"),("hub_channel_deliveries","last_error","TEXT")]{let columns=c.query(&format!("PRAGMA table_info({table})"),&[])?;if !columns.iter().any(|v|s(v,"name")==column){c.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {ty}"),&[])?;}}
            for (table, column, ty) in [
                ("hub_event_subscriptions", "consecutive_failures", "INTEGER NOT NULL DEFAULT 0"),
                ("hub_event_subscriptions", "credential_epoch", "INTEGER NOT NULL DEFAULT 0"),
                ("hub_signals", "delivery_hint", "TEXT"),
                ("hub_signals", "scoped_reply_intent", "BLOB"),
                ("hub_signals", "scoped_reply_recipient", "TEXT"),
                ("hub_device_control", "capability_epoch", "INTEGER NOT NULL DEFAULT 0"),
                ("hub_device_control", "custom_host_name", "TEXT"),
                ("hub_approval_cards", "external_message_ref", "TEXT"),
                ("hub_approval_cards", "next_retry_ms", "INTEGER NOT NULL DEFAULT 0"),
                ("hub_approval_cards", "attempts", "INTEGER NOT NULL DEFAULT 0"),
            ] {
                if !c.query(&format!("PRAGMA table_info({table})"), &[])?.iter().any(|col| col["name"] == column) {
                    c.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {ty}"), &[])?;
                    if column == "external_message_ref" {
                        // Pre-receipt handoffs cannot prove either external effect.
                        c.execute("UPDATE hub_approval_cards SET sent=0,notified=0", &[])?;
                    }
                }
            }
            for sql in ["CREATE INDEX IF NOT EXISTS idx_hub_signals_subject_seq ON hub_signals(subject,seq)","CREATE INDEX IF NOT EXISTS idx_hub_signals_signal_id ON hub_signals(signal_id)"]{c.execute(sql,&[])?;}
            c.execute("CREATE INDEX IF NOT EXISTS idx_hub_kv_principal ON hub_kv(principal_id)", &[])?;
            c.execute("INSERT OR IGNORE INTO hub_meta(key,int_val) VALUES('kv_seq',0)",&[])?;
            if !c.query("PRAGMA table_info(hub_plugin_services)", &[])?.iter().any(|col| col["name"] == "config_generation") {
                c.execute("ALTER TABLE hub_plugin_services ADD COLUMN config_generation TEXT;
                    UPDATE hub_plugin_services SET config_generation=lower(hex(randomblob(16)))", &[])?;
            }
            // The released local admin writer shares this WAL without writing
            // either bookkeeping column. Replace the trigger on existing databases too.
            let max_attempts = event_push::MAX_ATTEMPTS;
            let rotation_retired = event_push::ROTATION_RETIRED;
            c.execute(&format!("DROP TRIGGER IF EXISTS hub_event_credential_rotated;
                CREATE TRIGGER hub_event_credential_rotated
                AFTER UPDATE OF secret_b64,delivery_mode,expires_at_ms,status,updated_at_ms ON hub_event_subscriptions
                WHEN NEW.secret_b64!=OLD.secret_b64 OR NEW.delivery_mode!=OLD.delivery_mode
                     OR (NEW.status='active' AND (OLD.status!='active' OR NEW.expires_at_ms!=OLD.expires_at_ms OR NEW.updated_at_ms!=OLD.updated_at_ms))
                BEGIN
                    UPDATE hub_event_subscriptions
                    SET consecutive_failures=0,
                        credential_epoch=OLD.credential_epoch + CASE
                            WHEN NEW.secret_b64!=OLD.secret_b64 OR NEW.delivery_mode!=OLD.delivery_mode OR OLD.status!='active' THEN 1
                            ELSE 0 END
                    WHERE subscription_id=NEW.subscription_id;
                    UPDATE hub_event_deliveries SET status='failed',updated_at_ms=NEW.updated_at_ms,
                        last_error=CASE WHEN status='in_flight' AND OLD.status='active' AND NEW.status='active'
                            THEN '{rotation_retired}' ELSE last_error END
                    WHERE subscription_id=NEW.subscription_id AND status IN ('pending','in_flight') AND attempts>={max_attempts}
                      AND (SELECT credential_epoch FROM hub_event_subscriptions WHERE subscription_id=NEW.subscription_id)!=OLD.credential_epoch;
                END"), &[])?;
            c.execute("CREATE TRIGGER IF NOT EXISTS hub_service_installed AFTER INSERT ON hub_plugin_services WHEN NEW.config_generation IS NULL BEGIN
                UPDATE hub_plugin_services SET config_generation=lower(hex(randomblob(16))) WHERE plugin_id=NEW.plugin_id; END;
                CREATE TRIGGER IF NOT EXISTS hub_service_replaced AFTER UPDATE OF config_json ON hub_plugin_services WHEN NEW.config_json!=OLD.config_json BEGIN
                UPDATE hub_plugin_services SET config_generation=lower(hex(randomblob(16))) WHERE plugin_id=NEW.plugin_id; END;", &[])?;
            c.execute("DROP INDEX IF EXISTS idx_hub_channel_deliveries_ext_msg", &[])?;
            let delivery_columns = c.query("PRAGMA table_info(hub_channel_deliveries)", &[])?;
            if !delivery_columns.iter().any(|col| col["name"] == "outcome_ms") {
                c.execute("ALTER TABLE hub_channel_deliveries ADD COLUMN outcome_ms INTEGER", &[])?;
                // Record the predecessor's outcome time, never the upgrade time.
                c.execute("UPDATE hub_channel_deliveries SET outcome_ms=delivered_ms WHERE status IN ('delivered','failed','failed_permanent','effect_unknown')", &[])?;
            }
            // Sequence identifies a publication beyond signal retention. Keep signal_id
            // in the key as well: predecessor ledgers can contain repeated sequence numbers.
            if delivery_columns.iter().any(|col| col["name"] == "seq" && col["pk"] == 0) {
                c.execute("ALTER TABLE hub_channel_deliveries RENAME TO old_channel_deliveries", &[])?;
                c.execute(SCHEMA, &[])?;
                let columns = "rowid,plugin_id,principal_id,signal_id,seq,status,external_msg_id,from_listener_id,delivered_ms,reservation_id,attempts,next_retry_ms,last_error,outcome_ms";
                c.execute(&format!("INSERT INTO hub_channel_deliveries({columns}) SELECT {columns} FROM old_channel_deliveries;
                    DROP TABLE old_channel_deliveries"), &[])?;
            }
            c.execute("CREATE INDEX IF NOT EXISTS idx_hub_channel_deliveries_recent ON hub_channel_deliveries(plugin_id,principal_id,delivered_ms DESC);
                CREATE INDEX IF NOT EXISTS idx_channel_settled ON hub_channel_deliveries(plugin_id,principal_id,outcome_ms DESC) WHERE status='delivered'", &[])?;
            let parts = c.query("PRAGMA table_info(hub_channel_delivery_msgs)", &[])?;
            let legacy_parts = !parts.is_empty() && !parts.iter().any(|col| col["name"] == "seq");
            if legacy_parts {
                c.execute("ALTER TABLE hub_channel_delivery_msgs RENAME TO old_delivery_msgs", &[])?;
            }
            c.execute(DELIVERY_MSG_SCHEMA, &[])?;
            if legacy_parts {
                // Keep confirmed prefixes in insertion order across the upgrade.
                c.execute("INSERT INTO hub_channel_delivery_msgs(rowid,plugin_id,principal_id,external_msg_id,signal_id,from_listener_id,seq)
                           SELECT m.rowid,m.plugin_id,m.principal_id,m.external_msg_id,m.signal_id,m.from_listener_id,COALESCE(d.seq,0)
                           FROM old_delivery_msgs m LEFT JOIN hub_channel_deliveries d USING(plugin_id,principal_id,signal_id);
                           DROP TABLE old_delivery_msgs", &[])?;
            }
            c.execute("CREATE INDEX IF NOT EXISTS idx_channel_delivery_parts ON hub_channel_delivery_msgs(plugin_id,principal_id,seq)", &[])?;
            // Existing single-message deliveries retain reply and acknowledgment mappings.
            c.execute("INSERT OR IGNORE INTO hub_channel_delivery_msgs(plugin_id,principal_id,external_msg_id,signal_id,from_listener_id,seq) SELECT plugin_id,principal_id,external_msg_id,signal_id,COALESCE(from_listener_id,''),seq FROM hub_channel_deliveries WHERE external_msg_id IS NOT NULL",&[])?;
            // Materialize the sender once, rather than fetching payload bytes for every receipt.
            let signal_columns = c.query("PRAGMA table_info(hub_signals)", &[])?;
            if !signal_columns.iter().any(|r| r["name"] == "sender_principal_id") {
                c.execute("ALTER TABLE hub_signals ADD COLUMN sender_principal_id TEXT", &[])?;
                let mut after = 0;
                while let Some(row) = one(c, "SELECT seq,CAST(data AS TEXT) AS data FROM hub_signals WHERE seq>? ORDER BY seq LIMIT 1", &[json!(after)])? {
                    after = n(&row, "seq");
                    let data = parse(&row,"data");
                    if let Some(sender) = data["from"]["principal_id"].as_str() {
                        c.execute("UPDATE hub_signals SET sender_principal_id=? WHERE seq=?", &[json!(sender),json!(after)])?;
                    }
                }
                // Older versions stored arbitrary payloads and registration credentials here.
                c.execute("UPDATE hub_audit_log SET detail_json=NULL WHERE action IN ('send','register','unlisten','ack')", &[])?;
                for row in c.query("SELECT plugin_id,service_state_json,updated_ms FROM hub_plugin_services", &[])? {
                    let mut state = parse(&row, "service_state_json");
                    if state["cursor"].as_u64().is_some() && state["cursor_last_update_ms"].is_null() {
                        state["cursor_last_update_ms"] = row["updated_ms"].clone();
                        write_service_state(c, s(&row,"plugin_id"), &state)?;
                    }
                }
            }
            // Backfill the additive ID column without changing legacy payload bytes.
            for row in c.query("SELECT seq,CAST(data AS TEXT) AS data FROM hub_signals WHERE signal_id IS NULL",&[])?{let data=parse(&row,"data");if let Some(id)=data["signal_id"].as_str(){c.execute("UPDATE hub_signals SET signal_id=? WHERE seq=?",&[json!(id),row["seq"].clone()])?;}}
            // All business ACK writers, including a predecessor sharing this database,
            // commit the compact Human receipt in the same transaction as the live ACK.
            const HUMAN: &str = "json_extract(CASE WHEN json_valid(CAST(k.value AS TEXT)) THEN CAST(k.value AS TEXT) END,'$.harness')='human'";
            c.execute(&format!("CREATE TRIGGER IF NOT EXISTS retain_human_ack AFTER UPDATE OF acked_at_ms ON hub_signals
                WHEN NEW.acked_at_ms IS NOT NULL AND NEW.signal_id IS NOT NULL AND OLD.acked_at_ms IS NOT NEW.acked_at_ms
                BEGIN INSERT OR IGNORE INTO hub_ack_tombstones(seq,subject,signal_id,sender_principal_id,acked_at_ms)
                SELECT NEW.seq,NEW.subject,NEW.signal_id,NEW.sender_principal_id,NEW.acked_at_ms
                FROM hub_kv k WHERE k.key=substr(NEW.subject,13) AND {HUMAN}; END"), &[])?;
            if backfill_acks {
                c.execute(&format!("INSERT OR IGNORE INTO hub_ack_tombstones(seq,subject,signal_id,sender_principal_id,acked_at_ms)
                    SELECT s.seq,s.subject,s.signal_id,s.sender_principal_id,s.acked_at_ms FROM hub_signals s
                    JOIN hub_kv k ON k.key=substr(s.subject,13)
                    WHERE s.signal_id IS NOT NULL AND s.acked_at_ms>=? AND {HUMAN}"), &[json!(now_ms()-ACK_RETENTION_MS)])?;
            }
            Ok(())
        })?;
        Ok(db)
    }
}

// Policy-only and idle Hubs still bound retained history. The database clock
// also amortizes maintenance across RPCs and the channel-independent worker.
pub(super) fn maintain(c: &Connection) -> Result<(), String> {
    let now = now_ms();
    let last = one(
        c,
        "SELECT int_val FROM hub_meta WHERE key='last_maintenance_ms'",
        &[],
    )?
    .map(|row| n(&row, "int_val"))
    .unwrap_or(0);
    if now >= last && now - last < 60_000 {
        return Ok(());
    }
    prune(c)?;
    c.execute("INSERT INTO hub_meta(key,int_val) VALUES('last_maintenance_ms',?) ON CONFLICT(key) DO UPDATE SET int_val=excluded.int_val", &[json!(now)])?;
    Ok(())
}
pub(super) fn prune(c: &Connection) -> Result<(), String> {
    let cfg = stream_config(c, SIGNALS)?;
    let now = now_ms();
    super::management::prune_control(c, now)?;
    let cutoff = signal_cutoff(&cfg, now);
    if cutoff != i64::MIN {
        c.execute(
            "DELETE FROM hub_signals WHERE created_ms<?",
            &[json!(cutoff)],
        )?;
    }
    c.execute(
        "DELETE FROM hub_reply_grants WHERE expires_at_ms<?",
        &[json!(now)],
    )?;
    c.execute(
        "DELETE FROM hub_ack_tombstones WHERE acked_at_ms<?",
        &[json!(now - ACK_RETENTION_MS)],
    )?;
    c.execute(
        "UPDATE hub_signals SET msg_id=NULL WHERE created_ms<?",
        &[json!(duplicate_cutoff(&cfg, now))],
    )?;
    c.execute(
        "DELETE FROM hub_processed_replies WHERE processed_at_ms<?",
        &[json!(now - 604_800_000)],
    )?;
    c.execute(
        "DELETE FROM hub_channel_deliveries WHERE COALESCE(outcome_ms,delivered_ms)<? AND NOT EXISTS(SELECT 1 FROM hub_signals s WHERE s.seq=hub_channel_deliveries.seq AND s.signal_id=hub_channel_deliveries.signal_id)",
        &[json!(now - REPLY_WINDOW_MS)],
    )?;
    // Keep an orphaned quote mapping as long as a surviving delivery could
    // otherwise win the lookup, including across principals at the same address.
    c.execute(&format!("WITH bindings AS ({EXTERNAL_BINDINGS})
               DELETE FROM hub_channel_delivery_msgs AS m WHERE NOT EXISTS (
                   SELECT 1 FROM hub_channel_deliveries d
                   WHERE d.plugin_id=m.plugin_id AND d.principal_id=m.principal_id AND d.seq=m.seq AND d.signal_id=m.signal_id
               ) AND NOT EXISTS (
                   SELECT 1 FROM hub_channel_delivery_msgs other JOIN hub_channel_deliveries d
                   USING (plugin_id,principal_id,seq,signal_id)
                   WHERE other.plugin_id=m.plugin_id AND other.external_msg_id=m.external_msg_id
                     AND (other.principal_id=m.principal_id OR EXISTS (
                         SELECT 1 FROM bindings a JOIN bindings b
                           ON b.plugin_id=a.plugin_id AND b.chat=a.chat AND b.user=a.user
                         WHERE a.plugin_id=m.plugin_id AND a.principal_id=m.principal_id
                           AND b.principal_id=other.principal_id
                           AND typeof(a.chat)='text' AND typeof(a.user)='text'
                     ))
               )"), &[])?;
    c.execute(
        "DELETE FROM hub_event_subscriptions WHERE expires_at_ms<=?",
        &[json!(now)],
    )?;
    c.execute("DELETE FROM hub_event_deliveries WHERE NOT EXISTS(SELECT 1 FROM hub_signals s WHERE s.signal_id=hub_event_deliveries.signal_id)", &[])?;
    c.execute("DELETE FROM hub_consumer_acks WHERE NOT EXISTS(SELECT 1 FROM hub_signals s WHERE s.seq=hub_consumer_acks.seq)",&[])?;
    c.execute(
        "DELETE FROM hub_audit_log WHERE ts_ms<?",
        &[json!(now - 604_800_000)],
    )?;
    c.execute(
        "DELETE FROM hub_pairing_codes WHERE expires_ms<?",
        &[json!(now - 86_400_000)],
    )?;
    Ok(())
}
