use super::api::{api_with_timeout, ApiFailure, FailureKind};
use super::approvals::{
    approval_receipt, approval_status, deliver_approval, edit_approval, ApprovalMessages,
};
use super::bot_identity;
use super::control::rpc;
use super::delivery::{
    check_approval, delivery_frame, delivery_with_emit, send_message, OutboundState,
};
use super::formatting::plain_chunks;
use super::runtime::Event;
use crate::support::{emit, now_ms, str_at, try_emit};
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

struct Feedback {
    config: Value,
    target: FeedbackTarget,
    ready: Instant,
    deadline: Instant,
}
enum FeedbackTarget {
    Chat {
        chat: String,
        parts: VecDeque<String>,
    },
    Callback {
        id: String,
        text: &'static str,
    },
}
impl Feedback {
    fn run(&mut self, state: &Arc<Mutex<OutboundState>>) -> Result<bool, ApiFailure> {
        let budget = self.deadline.saturating_duration_since(Instant::now());
        if budget.is_zero() {
            return Err("Telegram feedback deadline exceeded".into());
        }
        match &mut self.target {
            FeedbackTarget::Chat { chat, parts } => {
                if let Some(text) = parts.front() {
                    send_message(
                        &self.config,
                        chat,
                        text,
                        &[],
                        budget.min(Duration::from_secs(8)),
                        Some(state),
                        |_| Ok(()),
                    )?;
                    parts.pop_front();
                }
                Ok(parts.is_empty())
            }
            FeedbackTarget::Callback { id, text } => api_with_timeout(
                &self.config,
                "answerCallbackQuery",
                json!({"callback_query_id":id,"text":text}),
                budget.min(Duration::from_secs(2)),
            )
            .map(|_| true),
        }
    }
}

fn feedback_worker(
    rx: mpsc::Receiver<Feedback>,
    events: mpsc::Sender<Event>,
    state: Arc<Mutex<OutboundState>>,
) {
    let mut pending: VecDeque<Feedback> = VecDeque::new();
    loop {
        pending.extend(rx.try_iter());
        let now = Instant::now();
        let mut seen = HashSet::new();
        let mut wake = None;
        let next = pending.iter().position(|work| {
            if let FeedbackTarget::Chat { chat, .. } = &work.target {
                if !seen.insert((bot_identity(&work.config), chat)) {
                    return false;
                }
            }
            let at = work.ready.min(work.deadline);
            wake = Some(wake.map_or(at, |old: Instant| old.min(at)));
            at <= now
        });
        if let Some((index, mut work)) = next.and_then(|i| pending.remove(i).map(|work| (i, work)))
        {
            match work.run(&state) {
                Ok(true) => {}
                Ok(false) => {
                    pending.insert(index, work);
                    continue;
                }
                Err(error) => {
                    let retry = match work.target {
                        FeedbackTarget::Callback { .. } => error.retryable(),
                        FeedbackTarget::Chat { .. } => {
                            error.kind == FailureKind::Deferred
                                || error.status == Some(429) && error.retryable()
                        }
                    };
                    if retry {
                        let default = if error.kind == FailureKind::Deferred {
                            100
                        } else {
                            500
                        };
                        work.ready = Instant::now()
                            + error
                                .retry_after
                                .map_or(Duration::from_millis(default), |seconds| {
                                    Duration::from_secs(seconds.min(60))
                                        .max(Duration::from_millis(default))
                                });
                        pending.insert(index, work);
                        continue;
                    }
                    eprintln!("Telegram feedback: {error}");
                }
            }
            let _ = events.send(Event::FeedbackDone);
        } else if let Some(at) = wake {
            match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(work) => pending.push_back(work),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else if let Ok(work) = rx.recv() {
            pending.push_back(work);
        } else {
            return;
        }
    }
}
pub(super) const OUTBOUND_QUEUE_CAPACITY: usize = 64;

pub(super) struct Outbound {
    deliveries: mpsc::SyncSender<(Value, Value)>,
    control: mpsc::SyncSender<(Value, Value)>,
    feedback: mpsc::SyncSender<Feedback>,
    pub(super) feedback_pending: usize,
    pub(super) state: Arc<Mutex<OutboundState>>,
}
impl Outbound {
    pub(super) fn new(events: mpsc::Sender<Event>) -> Self {
        let state = Arc::new(Mutex::new(OutboundState::default()));
        fn worker(state: Arc<Mutex<OutboundState>>) -> mpsc::SyncSender<(Value, Value)> {
            let (tx, rx) = mpsc::sync_channel::<(Value, Value)>(OUTBOUND_QUEUE_CAPACITY);
            if let Err(error) = std::thread::Builder::new().spawn(move || {
                let mut approvals = ApprovalMessages::new();
                while let Ok((config, request)) = rx.recv() {
                    match str_at(&request, "op").unwrap_or("") {
                        "deliver_approval" => {
                            approval_receipt(
                                &request,
                                deliver_approval(
                                    &config,
                                    &request,
                                    &mut approvals,
                                    &state,
                                    |remaining| check_approval(&request, &state, remaining),
                                ),
                            );
                        }
                        "on_approval_settled" => {
                            approval_receipt(
                                &request,
                                edit_approval(&config, &mut approvals, &request, &state),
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
        let (feedback, rx) = mpsc::sync_channel(OUTBOUND_QUEUE_CAPACITY);
        let shared = state.clone();
        if let Err(error) =
            std::thread::Builder::new().spawn(move || feedback_worker(rx, events, shared))
        {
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
        let parts = plain_chunks(&text).map(str::to_owned).collect();
        if !self.enqueue_feedback(config, FeedbackTarget::Chat { chat, parts }) {
            eprintln!("Telegram confirmation worker unavailable");
        }
    }
    pub(super) fn answer_callback(&mut self, config: &Value, id: String, ack: &Value) -> bool {
        let text = if ack["ok"] == true || ack["duplicate"] == true {
            approval_status(&ack["settlement"]).unwrap_or("Decision received")
        } else {
            "Could not record this decision. Check the approval on the Hub."
        };
        self.enqueue_feedback(config, FeedbackTarget::Callback { id, text })
    }
    fn enqueue_feedback(&mut self, config: &Value, target: FeedbackTarget) -> bool {
        let ready = Instant::now();
        if self.feedback_pending == OUTBOUND_QUEUE_CAPACITY
            || self
                .feedback
                .try_send(Feedback {
                    config: config.clone(),
                    target,
                    ready,
                    deadline: ready + Duration::from_secs(60),
                })
                .is_err()
        {
            return false;
        }
        self.feedback_pending += 1;
        true
    }
    pub(super) fn submit(&self, config: &Value, mut request: Value) {
        if matches!(
            str_at(&request, "op"),
            Some("on_acked" | "delivery_settled")
        ) {
            let _ = self.deliveries.try_send((config.clone(), request));
            return;
        }
        request["control_deadline_ms"] = json!(now_ms() + 8000);
        let tx = if request["op"] == "deliver" {
            &self.deliveries
        } else {
            &self.control
        };
        if tx.try_send((config.clone(), request.clone())).is_err() {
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
