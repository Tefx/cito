use super::api::{api_with_timeout, ApiFailure, FailureKind};
use super::approvals::{
    approval_receipt, approval_status, deliver_approval, edit_approval, ApprovalCallback,
    ApprovalMessages,
};
use super::control::rpc;
use super::delivery::{delivery_frame, delivery_with_emit, send, OutboundState};
use super::runtime::Event;
use crate::support::{emit, now_ms, str_at, try_emit};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

pub(super) enum OutboundRequest {
    Frame(Value, Value),
    ApprovalAck(Value, ApprovalCallback, Value),
}
pub(super) const OUTBOUND_QUEUE_CAPACITY: usize = 64;

pub(super) struct Outbound {
    deliveries: mpsc::SyncSender<OutboundRequest>,
    pub(super) control: mpsc::SyncSender<OutboundRequest>,
    feedback: mpsc::SyncSender<(Value, String, String)>,
    pub(super) feedback_pending: usize,
    pub(super) state: Arc<Mutex<OutboundState>>,
}
impl Outbound {
    pub(super) fn new(events: mpsc::Sender<Event>) -> Self {
        let state = Arc::new(Mutex::new(OutboundState::default()));
        fn worker(state: Arc<Mutex<OutboundState>>) -> mpsc::SyncSender<OutboundRequest> {
            let (tx, rx) = mpsc::sync_channel::<OutboundRequest>(OUTBOUND_QUEUE_CAPACITY);
            if let Err(error) = std::thread::Builder::new().spawn(move || {
                let mut approvals = ApprovalMessages::new();
                while let Ok(work) = rx.recv() {
                    let (config, request) = match work {
                        OutboundRequest::Frame(config, request) => (config, request),
                        OutboundRequest::ApprovalAck(config, callback, ack) => {
                            let text = if ack["ok"] == true {
                                approval_status(&ack["settlement"]).unwrap_or("Decision received")
                            } else {
                                "Could not record this decision. Check the approval on the Hub."
                            };
                            if let Err(error) = api_with_timeout(
                                &config,
                                "answerCallbackQuery",
                                json!({
                                    "callback_query_id":callback.query_id,"text":text
                                }),
                                Duration::from_secs(2),
                            ) {
                                eprintln!("Telegram approval callback: {error}");
                            }
                            if ack["ok"] == true {
                                if let Err(error) =
                                    edit_approval(&config, &mut approvals, &ack, Some(callback))
                                {
                                    eprintln!("Telegram approval settlement: {error}");
                                }
                            }
                            continue;
                        }
                    };
                    match str_at(&request, "op").unwrap_or("") {
                        "deliver_approval" => {
                            approval_receipt(
                                &request,
                                deliver_approval(&config, &request, &mut approvals),
                            );
                        }
                        "on_approval_settled" => {
                            approval_receipt(
                                &request,
                                edit_approval(&config, &mut approvals, &request, None),
                            );
                        }
                        "deliver" => {
                            delivery_with_emit(&config, &request, Some(&state), try_emit);
                        }
                        "delivery_settled" => {
                            if let Ok(mut state) = state.lock() {
                                state.on_delivery_settled(&config, &request);
                            }
                        }
                        "on_acked" => {
                            if let Ok(mut state) = state.lock() {
                                state.on_acked(&config, &request);
                            }
                        }
                        _ => {
                            let _ = try_emit(&rpc(&config, &request, Some(&state)));
                        }
                    }
                }
            }) {
                // The receiver is dropped: submissions fail immediately as backpressure.
                eprintln!("Cannot start Telegram outbound worker: {error}");
            }
            tx
        }
        // A confirmation may wait for a destination slot. Keep it off both the
        // control path and the delivery lane that must release that slot.
        let (feedback, rx) = mpsc::sync_channel::<(Value, String, String)>(OUTBOUND_QUEUE_CAPACITY);
        let shared = state.clone();
        if let Err(error) = std::thread::Builder::new().spawn(move || {
            while let Ok((config, chat, text)) = rx.recv() {
                if let Err(error) = send(&config, &chat, &text, now_ms() + 60_000, Some(&shared)) {
                    eprintln!("Telegram confirmation: {error}");
                }
                let _ = events.send(Event::FeedbackDone);
            }
        }) {
            eprintln!("Cannot start Telegram feedback worker: {error}");
        }
        Self {
            deliveries: worker(Arc::clone(&state)),
            control: worker(Arc::clone(&state)),
            feedback,
            feedback_pending: 0,
            state,
        }
    }
    pub(super) fn confirm(&mut self, config: &Value, chat: String, text: String) {
        if self.feedback.try_send((config.clone(), chat, text)).is_ok() {
            self.feedback_pending += 1;
        } else {
            eprintln!("Telegram confirmation worker unavailable");
        }
    }
    pub(super) fn submit(&self, config: &Value, mut request: Value) {
        if matches!(
            str_at(&request, "op"),
            Some("on_acked" | "delivery_settled")
        ) {
            let _ = self
                .deliveries
                .try_send(OutboundRequest::Frame(config.clone(), request));
            return;
        }
        request["control_deadline_ms"] = json!(now_ms() + 8000);
        let tx = if request["op"] == "deliver" {
            &self.deliveries
        } else {
            &self.control
        };
        if tx
            .try_send(OutboundRequest::Frame(config.clone(), request.clone()))
            .is_err()
        {
            if request["op"] == "deliver" {
                let unsettled = request["unsettled_retry"] == true;
                let failure = ApiFailure {
                    kind: if unsettled {
                        FailureKind::Unknown
                    } else {
                        FailureKind::Deferred
                    },
                    ..ApiFailure::from("Outbound queue is full")
                };
                emit(&delivery_frame(&request, &[], &Err(failure)));
            } else {
                if matches!(
                    str_at(&request, "op"),
                    Some("deliver_approval" | "on_approval_settled")
                ) {
                    approval_receipt(
                        &request,
                        Err(ApiFailure::deferred("Approval queue is full")),
                    );
                    return;
                }
                emit(
                    &json!({"op":"rpc_result","req_id":request["req_id"],"ok":false,"error":"Outbound queue is full"}),
                );
            }
        }
    }
}
