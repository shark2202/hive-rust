//! Deterministic fakes for the sender crate's tests.
//!
//! Trace: TOOL-07 (GAP-05). Upstream tests use monkeypatched clients and
//! `httpx` mocks; here every external seam is a trait (R-020: no public
//! network during tests).
//!
//! These types are compiled only under `cfg(test)`.

use std::sync::Mutex;

use serde_json::{Map, Value};

use crate::providers::{
    HttpError, HttpRequest, HttpResponse, HttpTransport, SmtpFailure, SmtpMessage, SmtpTransport,
};
use crate::registry::{CloudCredential, CloudError, IntegrationInfo, SenderCloud};

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|error| error.into_inner())
}

fn take<T: Clone>(slot: &Mutex<Option<T>>) -> Option<T> {
    lock(slot).clone()
}

/// Configurable Aden cloud fake.
#[derive(Default)]
pub struct FakeCloud {
    team_senders: Mutex<Option<Result<Vec<Value>, CloudError>>>,
    team_sender_calls: Mutex<usize>,
    credential: Mutex<Option<Result<Option<CloudCredential>, CloudError>>>,
    reserve: Mutex<Option<Result<Value, CloudError>>>,
    reserve_payloads: Mutex<Vec<Map<String, Value>>>,
    completed: Mutex<Vec<(String, Map<String, Value>)>>,
    usage: Mutex<Option<Result<Map<String, Value>, CloudError>>>,
    suppress: Mutex<Option<Result<Value, CloudError>>>,
    suppressions: Mutex<Option<Result<Vec<Value>, CloudError>>>,
    sends: Mutex<Option<Result<Vec<Value>, CloudError>>>,
    send_filters: Mutex<Vec<Map<String, Value>>>,
    integrations: Mutex<Option<Result<Vec<IntegrationInfo>, CloudError>>>,
    verified: Mutex<Option<Result<Vec<Value>, CloudError>>>,
    create: Mutex<Option<Result<Value, CloudError>>>,
    create_payloads: Mutex<Vec<Map<String, Value>>>,
}

impl FakeCloud {
    /// Set `list_team_senders`.
    pub fn set_team_senders(&self, result: Result<Vec<Value>, CloudError>) {
        *lock(&self.team_senders) = Some(result);
    }

    /// Number of `list_team_senders` calls.
    pub fn team_sender_calls(&self) -> usize {
        *lock(&self.team_sender_calls)
    }

    /// Set `get_credential`.
    pub fn set_credential(
        &self,
        _integration_id: &str,
        result: Result<Option<CloudCredential>, CloudError>,
    ) {
        *lock(&self.credential) = Some(result);
    }

    /// Set `reserve_send`.
    pub fn set_reserve(&self, result: Result<Value, CloudError>) {
        *lock(&self.reserve) = Some(result);
    }

    /// Payloads passed to `reserve_send`.
    pub fn reserve_payloads(&self) -> Vec<Map<String, Value>> {
        lock(&self.reserve_payloads).clone()
    }

    /// Outcomes passed to `complete_send`.
    pub fn completed(&self) -> Vec<(String, Map<String, Value>)> {
        lock(&self.completed).clone()
    }

    /// Set `sender_usage_today`.
    pub fn set_usage(&self, result: Result<Map<String, Value>, CloudError>) {
        *lock(&self.usage) = Some(result);
    }

    /// Set `suppress_recipient`.
    pub fn set_suppress(&self, result: Result<Value, CloudError>) {
        *lock(&self.suppress) = Some(result);
    }

    /// Set `list_suppressions`.
    pub fn set_suppressions(&self, result: Result<Vec<Value>, CloudError>) {
        *lock(&self.suppressions) = Some(result);
    }

    /// Set `list_sends`.
    pub fn set_sends(&self, result: Result<Vec<Value>, CloudError>) {
        *lock(&self.sends) = Some(result);
    }

    /// Filters passed to `list_sends`.
    pub fn send_filters(&self) -> Vec<Map<String, Value>> {
        lock(&self.send_filters).clone()
    }

    /// Set `list_integrations`.
    pub fn set_integrations(&self, result: Result<Vec<IntegrationInfo>, CloudError>) {
        *lock(&self.integrations) = Some(result);
    }

    /// Set `list_provider_verified_senders`.
    pub fn set_verified(&self, result: Result<Vec<Value>, CloudError>) {
        *lock(&self.verified) = Some(result);
    }

    /// Set `create_team_sender`.
    pub fn set_create(&self, result: Result<Value, CloudError>) {
        *lock(&self.create) = Some(result);
    }

    /// Payloads passed to `create_team_sender`.
    pub fn create_payloads(&self) -> Vec<Map<String, Value>> {
        lock(&self.create_payloads).clone()
    }
}

impl SenderCloud for FakeCloud {
    fn list_team_senders(&self) -> Result<Vec<Value>, CloudError> {
        *lock(&self.team_sender_calls) += 1;
        take(&self.team_senders).unwrap_or_else(|| Err(CloudError::new("no fake team senders")))
    }

    fn get_credential(&self, _integration_id: &str) -> Result<Option<CloudCredential>, CloudError> {
        take(&self.credential).unwrap_or_else(|| Err(CloudError::new("no fake credential")))
    }

    fn reserve_send(&self, payload: &Map<String, Value>) -> Result<Value, CloudError> {
        lock(&self.reserve_payloads).push(payload.clone());
        take(&self.reserve).unwrap_or_else(|| Err(CloudError::new("no fake reservation")))
    }

    fn complete_send(&self, send_id: &str, outcome: &Map<String, Value>) -> Result<(), CloudError> {
        lock(&self.completed).push((send_id.to_string(), outcome.clone()));
        Ok(())
    }

    fn sender_usage_today(&self) -> Result<Map<String, Value>, CloudError> {
        take(&self.usage).unwrap_or_else(|| Err(CloudError::new("no fake usage")))
    }

    fn suppress_recipient(
        &self,
        email: &str,
        reason: &str,
        note: &str,
    ) -> Result<Value, CloudError> {
        take(&self.suppress)
            .unwrap_or_else(|| Err(CloudError::new(format!("{email}/{reason}/{note}"))))
    }

    fn list_suppressions(&self) -> Result<Vec<Value>, CloudError> {
        take(&self.suppressions).unwrap_or_else(|| Err(CloudError::new("no fake suppressions")))
    }

    fn list_sends(&self, filters: &Map<String, Value>) -> Result<Vec<Value>, CloudError> {
        lock(&self.send_filters).push(filters.clone());
        take(&self.sends).unwrap_or_else(|| Err(CloudError::new("no fake sends")))
    }

    fn list_integrations(&self) -> Result<Vec<IntegrationInfo>, CloudError> {
        take(&self.integrations).unwrap_or_else(|| Err(CloudError::new("no fake integrations")))
    }

    fn list_provider_verified_senders(
        &self,
        _provider: &str,
        _secret: &Map<String, Value>,
    ) -> Result<Vec<Value>, CloudError> {
        take(&self.verified).unwrap_or_else(|| Err(CloudError::new("no fake verified senders")))
    }

    fn create_team_sender(&self, payload: &Map<String, Value>) -> Result<Value, CloudError> {
        lock(&self.create_payloads).push(payload.clone());
        take(&self.create).unwrap_or_else(|| Err(CloudError::new("no fake create")))
    }
}

/// Configurable one-shot HTTP transport fake.
#[derive(Default)]
pub struct FakeHttp {
    response: Mutex<Option<Result<HttpResponse, HttpError>>>,
    requests: Mutex<Vec<HttpRequest>>,
}

impl FakeHttp {
    /// Respond with a status/body (no extra headers).
    pub fn with_response(self, status: u16, body: impl Into<String>) -> Self {
        *lock(&self.response) = Some(Ok(HttpResponse {
            status,
            headers: Vec::new(),
            body: body.into(),
        }));
        self
    }

    /// Respond with status, headers and body.
    pub fn with_response_headers(
        self,
        status: u16,
        headers: Vec<(String, String)>,
        body: impl Into<String>,
    ) -> Self {
        *lock(&self.response) = Some(Ok(HttpResponse {
            status,
            headers,
            body: body.into(),
        }));
        self
    }

    /// Fail at the transport layer.
    pub fn with_error(self, error: HttpError) -> Self {
        *lock(&self.response) = Some(Err(error));
        self
    }

    /// Requests captured so far.
    pub fn requests(&self) -> Vec<HttpRequest> {
        lock(&self.requests).clone()
    }
}

impl HttpTransport for FakeHttp {
    fn post_json(&self, request: &HttpRequest) -> Result<HttpResponse, HttpError> {
        lock(&self.requests).push(request.clone());
        take(&self.response).unwrap_or_else(|| Err(HttpError::Other("no fake response".into())))
    }
}

/// Configurable SMTP transport fake.
#[derive(Default)]
pub struct FakeSmtp {
    failure: Mutex<Option<SmtpFailure>>,
    messages: Mutex<Vec<SmtpMessage>>,
}

impl FakeSmtp {
    /// Make the next send fail with `failure`.
    pub fn with_failure(self, failure: SmtpFailure) -> Self {
        *lock(&self.failure) = Some(failure);
        self
    }

    /// Messages captured so far.
    pub fn messages(&self) -> Vec<SmtpMessage> {
        lock(&self.messages).clone()
    }
}

impl SmtpTransport for FakeSmtp {
    fn send(&self, message: &SmtpMessage) -> Result<(), SmtpFailure> {
        lock(&self.messages).push(message.clone());
        match lock(&self.failure).clone() {
            Some(failure) => Err(failure),
            None => Ok(()),
        }
    }
}
