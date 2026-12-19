//! Ordinary approval questions answered by the client that sent the request.
//!
//! A client's answer cannot be attributed to a person: an MCP client may answer it with a hook
//! or an automatic mode. So the client may only approve one operation of an ordinary mutating
//! risk class, or decline. Session permissions and sensitive risk classes (destructive, secret,
//! code execution, privilege-sensitive) are decided only in the broker's own approval window.
use async_trait::async_trait;
use semwright_core::{Approval, ApprovalAnswer, Approver};
use semwright_protocol::{ClientDecision, ServerMessage};
use semwright_types::{Error, ErrorCode, Result, Risk, unique_id};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::approval_dialog::{APPROVAL_TIMEOUT, describe};

/// Only ordinary changes may be approved from the client, and only one at a time.
/// A plugin pairing question is never put to a client: the agent's own client could answer it.
pub fn client_may_answer(approval: &Approval) -> bool {
    approval.pairing.is_none() && matches!(approval.risk, Risk::MutatingReversible | Risk::Mutating)
}

struct Route {
    connection: String,
    outbox: mpsc::Sender<ServerMessage>,
}

struct Pending {
    connection: String,
    reply: oneshot::Sender<ClientDecision>,
}

/// Which in-flight requests belong to a connection that accepted questions, and which
/// questions are waiting for that connection's answer.
#[derive(Default)]
pub struct ClientQuestions {
    routes: Mutex<BTreeMap<(String, String), Route>>,
    pending: Mutex<BTreeMap<String, Pending>>,
}

/// Removes a request's route when the request ends.
pub struct RouteGuard {
    questions: Arc<ClientQuestions>,
    key: (String, String),
}

impl Drop for RouteGuard {
    fn drop(&mut self) {
        if let Ok(mut routes) = self.questions.routes.lock() {
            routes.remove(&self.key);
        }
    }
}

/// Removes a question that was not answered in time or whose request was cancelled.
struct PendingGuard<'a> {
    questions: &'a ClientQuestions,
    question: String,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.questions.pending.lock() {
            pending.remove(&self.question);
        }
    }
}

fn poisoned() -> Error {
    Error::new(ErrorCode::Internal, "Approval question lock poisoned")
}

impl ClientQuestions {
    /// Route approval questions for one request to the connection that sent it.
    pub fn route(
        self: &Arc<Self>,
        session: &str,
        request_id: &str,
        connection: &str,
        outbox: mpsc::Sender<ServerMessage>,
    ) -> Result<RouteGuard> {
        let key = (session.to_owned(), request_id.to_owned());
        self.routes.lock().map_err(|_| poisoned())?.insert(
            key.clone(),
            Route {
                connection: connection.to_owned(),
                outbox,
            },
        );
        Ok(RouteGuard {
            questions: self.clone(),
            key,
        })
    }

    /// Deliver an answer. Ignored unless it comes from the connection the question was sent to.
    pub fn answer(&self, connection: &str, question: &str, decision: ClientDecision) {
        let Ok(mut pending) = self.pending.lock() else {
            return;
        };
        if pending
            .get(question)
            .is_some_and(|entry| entry.connection == connection)
            && let Some(entry) = pending.remove(question)
        {
            let _ = entry.reply.send(decision);
        }
    }

    /// Ask the client that sent this request. `None` when that client did not accept questions.
    async fn ask(
        &self,
        approval: &Approval,
        cancellation: &CancellationToken,
    ) -> Option<Result<ClientDecision>> {
        let key = (approval.session.clone(), approval.request_id.clone());
        let (connection, outbox) = {
            let routes = match self.routes.lock() {
                Ok(routes) => routes,
                Err(_) => return Some(Err(poisoned())),
            };
            let route = routes.get(&key)?;
            (route.connection.clone(), route.outbox.clone())
        };
        let question = unique_id();
        let (reply, answer) = oneshot::channel();
        match self.pending.lock() {
            Ok(mut pending) => {
                pending.insert(
                    question.clone(),
                    Pending {
                        connection: connection.clone(),
                        reply,
                    },
                );
            }
            Err(_) => return Some(Err(poisoned())),
        }
        let _pending = PendingGuard {
            questions: self,
            question: question.clone(),
        };
        let (heading, body) = client_question(approval);
        let sent = tokio::time::timeout(
            Duration::from_secs(5),
            outbox.send(ServerMessage::ApprovalQuestion {
                question,
                request_id: approval.request_id.clone(),
                heading,
                body,
            }),
        )
        .await;
        if !matches!(sent, Ok(Ok(()))) {
            // The client cannot be asked; the broker's own window still can.
            return Some(Ok(ClientDecision::UseWindow));
        }
        // Delivered to the client, which decides whether a person sees it.
        approval.shown.mark("client");
        Some(tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(Error::new(
                ErrorCode::Cancelled,
                "Approval request cancelled before dispatch",
            )),
            answer = tokio::time::timeout(APPROVAL_TIMEOUT, answer) => match answer {
                Ok(Ok(decision)) => Ok(decision),
                // The connection closed before answering.
                Ok(Err(_)) => Ok(ClientDecision::Decline),
                Err(_) => Err(Error::new(
                    ErrorCode::ConsentRequired,
                    "Approval expired before dispatch",
                )),
            },
        })
    }
}

/// The heading and body put to the client. Every interpolated value is broker-owned or escaped.
pub fn client_question(approval: &Approval) -> (String, String) {
    let (heading, details) = describe(approval);
    let mut body = details;
    body.push_str(
        "\n\nApprove once allows only this action. To allow it for the rest of the session, open the Semwright approval window.",
    );
    (heading, body)
}

/// Put ordinary questions to the requesting client when it accepted them; everything else, and
/// any client that chooses the window, goes to the broker's own approval window.
pub struct RoutedApprover {
    questions: Arc<ClientQuestions>,
    window: Arc<dyn Approver>,
}

impl RoutedApprover {
    pub fn new(questions: Arc<ClientQuestions>, window: Arc<dyn Approver>) -> Self {
        Self { questions, window }
    }
}

/// What a client's decision allows. A client can never grant a session permission.
pub fn client_answer(decision: ClientDecision) -> Option<ApprovalAnswer> {
    match decision {
        ClientDecision::ApproveOnce => Some(ApprovalAnswer::ClientOnce),
        ClientDecision::Decline => Some(ApprovalAnswer::Declined),
        ClientDecision::UseWindow => None,
    }
}

#[async_trait]
impl Approver for RoutedApprover {
    async fn approve(
        &self,
        approval: Approval,
        cancellation: CancellationToken,
    ) -> Result<ApprovalAnswer> {
        if client_may_answer(&approval)
            && let Some(decision) = self.questions.ask(&approval, &cancellation).await
            && let Some(answer) = client_answer(decision?)
        {
            return Ok(answer);
        }
        self.window.approve(approval, cancellation).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use semwright_core::{GrantOffer, GrantScope, NoApprover};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SESSION: &str = "0123456789abcdef0123456789abcdef";
    const REQUEST: &str = "fedcba9876543210fedcba9876543210";

    fn approval(risk: Risk) -> Approval {
        Approval {
            session: SESSION.into(),
            request_id: REQUEST.into(),
            command: "driver.figma.frame.rename".into(),
            summary: "Rename frame".into(),
            backend: "driver:figma".into(),
            risk,
            grant_offer: Some(GrantOffer {
                provider: "driver:figma".into(),
                app: None,
                risk,
                ttl_seconds: 900,
                max_operations: 50,
                max_operations_per_minute: 20,
                max_items_per_operation: 25,
                window_capture: false,
            }),
            escalation: None,
            pairing: None,
            shown: Default::default(),
        }
    }

    /// Stands in for the broker window: counts calls and grants a session permission.
    struct Window(Arc<AtomicUsize>);
    #[async_trait]
    impl Approver for Window {
        async fn approve(&self, _: Approval, _: CancellationToken) -> Result<ApprovalAnswer> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ApprovalAnswer::Session(GrantScope::Command))
        }
    }

    /// Answers every question from the client side with `decision`, as an automated client could.
    fn client(
        questions: Arc<ClientQuestions>,
        decision: ClientDecision,
    ) -> (RouteGuard, tokio::task::JoinHandle<usize>) {
        let (tx, mut rx) = mpsc::channel(4);
        let guard = questions.route(SESSION, REQUEST, "connection", tx).unwrap();
        let task = tokio::spawn(async move {
            let mut asked = 0;
            while let Some(message) = rx.recv().await {
                if let ServerMessage::ApprovalQuestion { question, .. } = message {
                    asked += 1;
                    questions.answer("connection", &question, decision);
                }
            }
            asked
        });
        (guard, task)
    }

    #[test]
    fn only_ordinary_changes_may_be_answered_by_a_client() {
        assert!(client_may_answer(&approval(Risk::MutatingReversible)));
        assert!(client_may_answer(&approval(Risk::Mutating)));
        for risk in [
            Risk::ReadOnly,
            Risk::Destructive,
            Risk::SecretAccess,
            Risk::CodeExecution,
            Risk::PrivilegeSensitive,
        ] {
            assert!(!client_may_answer(&approval(risk)), "{risk:?}");
        }
    }

    #[test]
    fn a_pairing_question_is_never_put_to_a_client() {
        let mut question = approval(Risk::MutatingReversible);
        question.pairing = Some(semwright_types::PairingPrompt {
            id: "0123456789abcdef".into(),
            client: "Figma plugin".into(),
            detail: String::new(),
            comparison_code: "482913".into(),
            remembered: None,
        });
        assert!(!client_may_answer(&question));
    }

    #[test]
    fn a_client_can_never_grant_a_session_permission() {
        assert_eq!(
            client_answer(ClientDecision::ApproveOnce),
            Some(ApprovalAnswer::ClientOnce)
        );
        assert_eq!(
            client_answer(ClientDecision::Decline),
            Some(ApprovalAnswer::Declined)
        );
        assert_eq!(client_answer(ClientDecision::UseWindow), None);
    }

    #[tokio::test]
    async fn an_ordinary_change_is_approved_once_by_the_client_without_the_window() {
        let questions = Arc::new(ClientQuestions::default());
        let window = Arc::new(AtomicUsize::new(0));
        let approver = RoutedApprover::new(questions.clone(), Arc::new(Window(window.clone())));
        let (guard, _client) = client(questions, ClientDecision::ApproveOnce);
        let answer = approver
            .approve(approval(Risk::MutatingReversible), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(answer, ApprovalAnswer::ClientOnce);
        assert_eq!(window.load(Ordering::SeqCst), 0);
        drop(guard);
        drop(approver);
    }

    #[tokio::test]
    async fn sensitive_risk_never_reaches_the_client() {
        let questions = Arc::new(ClientQuestions::default());
        let window = Arc::new(AtomicUsize::new(0));
        let approver = RoutedApprover::new(questions.clone(), Arc::new(Window(window.clone())));
        let (guard, client) = client(questions.clone(), ClientDecision::ApproveOnce);
        approver
            .approve(approval(Risk::Destructive), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(window.load(Ordering::SeqCst), 1);
        drop(guard);
        drop(approver);
        drop(questions);
        assert_eq!(client.await.unwrap(), 0);
    }

    #[tokio::test]
    async fn choosing_the_window_lets_only_the_window_grant_a_session() {
        let questions = Arc::new(ClientQuestions::default());
        let window = Arc::new(AtomicUsize::new(0));
        let approver = RoutedApprover::new(questions.clone(), Arc::new(Window(window.clone())));
        let (_guard, _client) = client(questions, ClientDecision::UseWindow);
        let answer = approver
            .approve(approval(Risk::Mutating), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(answer, ApprovalAnswer::Session(GrantScope::Command));
        assert_eq!(window.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn requests_from_clients_that_did_not_accept_questions_use_the_window() {
        let window = Arc::new(AtomicUsize::new(0));
        let approver = RoutedApprover::new(
            Arc::new(ClientQuestions::default()),
            Arc::new(Window(window.clone())),
        );
        approver
            .approve(approval(Risk::MutatingReversible), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(window.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn another_connection_cannot_answer_the_question() {
        let questions = Arc::new(ClientQuestions::default());
        let (tx, mut rx) = mpsc::channel(4);
        let _guard = questions.route(SESSION, REQUEST, "owner", tx).unwrap();
        let intruder = questions.clone();
        tokio::spawn(async move {
            while let Some(ServerMessage::ApprovalQuestion { question, .. }) = rx.recv().await {
                intruder.answer("other", &question, ClientDecision::ApproveOnce);
            }
        });
        let token = CancellationToken::new();
        let cancel = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            cancel.cancel();
        });
        let error = RoutedApprover::new(questions, Arc::new(NoApprover))
            .approve(approval(Risk::MutatingReversible), token)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
    }
}
