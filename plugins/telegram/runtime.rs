use super::api::{api, api_with_timeout, bot_username, ApiFailure, POLL_LIMIT};
use super::bot_identity;
use super::inbound::Runtime;
use crate::support::{emit, now_ms, stdin_events, str_at};
use serde_json::{json, Value};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub(super) fn permanent_poll_error(error: &ApiFailure) -> bool {
    matches!(error.status, Some(401 | 403))
}
#[derive(Default)]
struct PollBackoff {
    failures: u32,
}
impl PollBackoff {
    fn failed(&mut self, error: &ApiFailure, jitter_ms: u64) -> (bool, Duration) {
        self.failures = self.failures.saturating_add(1);
        let delay = 500u64.saturating_mul(1 << self.failures.saturating_sub(1).min(6));
        (
            self.failures >= 3,
            Duration::from_millis(delay + jitter_ms.min(499)).max(Duration::from_secs(
                error.retry_after.unwrap_or(0).min(u32::MAX.into()),
            )),
        )
    }
    fn succeeded(&mut self) {
        self.failures = 0;
    }
}

pub(super) enum Event {
    FeedbackDone,
    Request(Value),
    Poll(u64, bool, std::result::Result<Value, ApiFailure>),
    ServiceLabel(Value, std::result::Result<String, ApiFailure>),
}
pub fn main() {
    let (tx, rx) = mpsc::channel::<Event>();
    stdin_events(tx.clone(), Event::Request);
    let mut runtime = Runtime::new(json!({}), tx.clone());
    let mut polling = false;
    let mut backoff = PollBackoff::default();
    let mut next_poll = std::time::Instant::now();
    let mut healthy_reported = false;
    let mut paused = false;
    let mut poll_generation = 0u64;
    let mut label_backoff = PollBackoff::default();
    let mut label_emitted = false;
    let mut label_pending = false;
    let mut next_label = None;
    loop {
        let can_poll = !polling && !paused && runtime.can_poll();
        let wake_at = can_poll
            .then_some(next_poll)
            .into_iter()
            .chain(next_label.filter(|_| !label_pending))
            .chain(runtime.rollover_retry_at())
            .min();
        let event = if let Some(wake_at) = wake_at {
            match rx.recv_timeout(wake_at.saturating_duration_since(Instant::now())) {
                Ok(event) => Some(event),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => return,
            }
        } else {
            match rx.recv() {
                Ok(event) => Some(event),
                Err(_) => return,
            }
        };
        match event {
            Some(Event::FeedbackDone) => runtime.outbound.feedback_pending -= 1,
            Some(Event::Request(req)) => {
                if req["retryable"] == true
                    && matches!(
                        str_at(&req, "op"),
                        Some("reply_ack" | "pair_ack" | "approval_decision_ack")
                    )
                {
                    next_poll = Instant::now() + Duration::from_secs(1);
                }
                let configured = req["op"] == "configure";
                let config_changed = configured && req["hub_config"] != runtime.config;
                let mode_changed = configured
                    && req["inbound_mode"].as_str().unwrap_or("primary") != runtime.inbound_mode;
                if !runtime.request(req) {
                    return;
                }
                if config_changed || mode_changed || (configured && paused) {
                    poll_generation = poll_generation.wrapping_add(1);
                    healthy_reported = false;
                    paused = false;
                    backoff.succeeded();
                    next_poll = std::time::Instant::now();
                }
                if config_changed {
                    label_backoff.succeeded();
                    label_emitted = false;
                }
                if configured {
                    next_label = (str_at(&runtime.config, "botToken").is_some()
                        && (!label_emitted || runtime.inbound_mode == "outbound_only"))
                        .then(Instant::now);
                }
            }
            Some(Event::ServiceLabel(config, label)) => {
                label_pending = false;
                if config == runtime.config {
                    match label {
                        Ok(username) => {
                            let label = format!("@{username}");
                            let switched = bot_identity(&config).is_some_and(|bot| {
                                runtime.outbound.state.lock().is_ok_and(|mut state| {
                                    state.set_bot_username(bot, username.clone())
                                })
                            });
                            let mut health = json!({"op":"health","service_label":label,"bot_username":username});
                            if switched {
                                health["delivery_unverified"] = json!(true);
                            }
                            // Credential lookup cannot prove that inbound polling is healthy.
                            label_backoff.succeeded();
                            if runtime.inbound_mode == "outbound_only" {
                                health["error"] = Value::Null;
                            }
                            emit(&health);
                            label_emitted = true;
                            next_label = None;
                        }
                        Err(error) => {
                            let (_, delay) = label_backoff.failed(&error, now_ms() % 500);
                            next_label = Some(Instant::now() + delay);
                            if runtime.inbound_mode == "outbound_only" {
                                emit(
                                    &json!({"op":"health","error":"Could not verify the bot. Check the Bot Token and connection, then try Send Test."}),
                                );
                            }
                        }
                    }
                }
            }
            Some(Event::Poll(generation, rollover_probe, result)) => {
                polling = false;
                if generation == poll_generation && runtime.inbound_mode != "outbound_only" {
                    match result {
                        Ok(updates) => {
                            backoff.succeeded();
                            if !healthy_reported {
                                emit(&json!({"op":"health","error":null}));
                                healthy_reported = true;
                            }
                            runtime.updates(updates, rollover_probe);
                        }
                        Err(e) => {
                            eprintln!("Telegram polling: {e}");
                            let conflict = e.status == Some(409);
                            let guidance = if conflict {
                                "Inbound polling conflict: this bot is active on another Hub or webhook. Alerts still work. Use Alerts Only on this Hub or configure a dedicated bot."
                            } else if e.status == Some(401) {
                                "Check or replace the Bot Token in Human Channels Settings."
                            } else {
                                "Check the network, Bot Token, and bot permissions."
                            };
                            let (report, delay) = backoff.failed(&e, now_ms() % 500);
                            paused = permanent_poll_error(&e);
                            if paused || report || conflict {
                                healthy_reported = false;
                                emit(
                                    &json!({"op":"health","error":format!("Cannot receive replies or pair accounts: {e}. {guidance}")}),
                                );
                            }
                            next_poll = std::time::Instant::now() + delay;
                        }
                    }
                }
            }
            None => {}
        }
        runtime.retry_rollover();
        // Single-flight identity lookup; configure frames remain responsive even
        // when the network stalls or credentials change during a lookup.
        if !label_pending && next_label.is_some_and(|at| Instant::now() >= at) {
            next_label = None;
            label_pending = true;
            let config = runtime.config.clone();
            let tx = tx.clone();
            if let Err(error) = std::thread::Builder::new().spawn(move || {
                let label = api_with_timeout(&config, "getMe", json!({}), Duration::from_secs(8))
                    .and_then(|me| {
                        bot_username(&me, &config)
                            .ok_or_else(|| "Bot username is unavailable".into())
                    });
                let _ = tx.send(Event::ServiceLabel(config, label));
            }) {
                eprintln!("Cannot start Telegram identity lookup: {error}");
                return;
            }
        }
        if !polling && !paused && runtime.can_poll() && std::time::Instant::now() >= next_poll {
            polling = true;
            let generation = poll_generation;
            let config = runtime.config.clone();
            let rollover_probe = runtime.rollover_probe(now_ms());
            let mut params = json!({"timeout":25,"limit":POLL_LIMIT,"allowed_updates":["message","callback_query"]});
            if !rollover_probe {
                params["offset"] = json!(runtime.cursor);
            }
            let tx = tx.clone();
            if let Err(error) = std::thread::Builder::new().spawn(move || {
                let r = api(&config, "getUpdates", params);
                let _ = tx.send(Event::Poll(generation, rollover_probe, r));
            }) {
                eprintln!("Cannot start Telegram polling: {error}");
                return;
            }
            next_poll = std::time::Instant::now() + Duration::from_millis(100);
        }
    }
}

#[cfg(test)]
#[path = "tests/runtime.rs"]
mod tests;
