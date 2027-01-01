use agentbench_core::{
    Answer, ApiError, Id, Message, NewSession, Overview, SendMessage, Session, SessionId,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

pub const WATCH_WAIT: u64 = 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub url: String,
    pub token: String,
    pub pin: String,
}

static PIN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn set_pin(pin: Option<String>) {
    let _ = PIN.set(pin.unwrap_or_default());
}

pub fn default_pin() -> String {
    PIN.get().cloned().filter(|p| !p.trim().is_empty()).or_else(|| std::env::var("AGENTBENCH_FINGERPRINT").ok()).unwrap_or_default()
}

impl Server {
    pub fn from_target(url: String, token: Option<String>) -> Result<Server, String> {
        if let Some(link) = agentbench_core::pairing::Pairing::parse(&url) {
            let pin = if link.fp.trim().is_empty() { default_pin() } else { link.fp.clone() };
            return Ok(Server { url: link.url, token: link.token, pin });
        }
        match token.filter(|t| !t.trim().is_empty()) {
            Some(token) => Ok(Server::new(url, token)),
            None => Err(format!("{url} needs a token: pass --token or a pairing link")),
        }
    }

    pub fn new(url: String, token: String) -> Server {
        let pin = if url.trim().starts_with("https://") { default_pin() } else { String::new() };
        Server { url, token, pin }
    }

    pub fn http(&self) -> reqwest::Client {
        crate::http::pinned(&self.pin)
    }

    pub fn base(&self) -> String {
        let url = self.url.trim().trim_end_matches('/');
        if url.starts_with("http://") || url.starts_with("https://") {
            url.to_string()
        } else {
            format!("http://{url}")
        }
    }
}

#[derive(Clone)]
pub struct Net {
    server: Server,
    http: reqwest::Client,
}

fn reason(e: &reqwest::Error) -> String {
    let mut out = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        let text = cause.to_string();
        if !out.contains(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = cause.source();
    }
    out
}

async fn read<T: DeserializeOwned>(r: reqwest::Response) -> Result<T, String> {
    let status = r.status();
    if status.is_success() {
        return r.json().await.map_err(|e| reason(&e));
    }
    Err(match r.json::<ApiError>().await {
        Ok(e) => e.error,
        Err(_) => status.to_string(),
    })
}

async fn done(r: reqwest::Response) -> Result<(), String> {
    if r.status().is_success() {
        return Ok(());
    }
    read::<serde_json::Value>(r).await.map(|_| ())
}

impl Net {
    pub fn new(server: Server) -> Net {
        Net { http: server.http(), server }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.server.base()))
            .bearer_auth(&self.server.token)
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        let r = self.request(reqwest::Method::GET, path).send().await.map_err(|e| reason(&e))?;
        read(r).await
    }

    async fn post<B: Serialize>(
        &self,
        path: &str,
        body: Option<&B>,
    ) -> Result<reqwest::Response, String> {
        let mut req = self.request(reqwest::Method::POST, path);
        if let Some(b) = body {
            req = req.json(b);
        }
        req.send().await.map_err(|e| reason(&e))
    }

    pub async fn usage(&self) -> Result<agentbench_core::UsageReport, String> {
        self.get("/api/usage").await
    }

    pub async fn issue_work(&self, id: Id) -> Result<agentbench_core::work::IssueWork, String> {
        self.get(&format!("/api/issues/{id}/work")).await
    }

    pub async fn worktree_base(&self, project: Id, worktree: Id) -> Result<Option<String>, String> {
        let trees: Vec<agentbench_core::Worktree> = self.get(&format!("/api/projects/{project}/worktrees")).await?;
        Ok(trees.into_iter().find(|w| w.id == worktree).and_then(|w| w.base))
    }

    pub async fn slots(&self) -> Result<Option<String>, String> {
        let state: agentbench_core::AutopilotState = self.get("/api/autopilot").await?;
        Ok(state.slots_line().filter(|_| state.enabled))
    }

    pub async fn pressure(&self) -> Result<Option<agentbench_core::HostPressure>, String> {
        let state: agentbench_core::AutopilotState = self.get("/api/autopilot").await?;
        Ok(state.pressure.filter(|p| p.enabled))
    }

    pub async fn set_pressure_lines(&self, patch: &agentbench_core::AutopilotPatch) -> Result<(), String> {
        let r = self.request(reqwest::Method::PATCH, "/api/autopilot").json(patch).send().await.map_err(|e| reason(&e))?;
        done(r).await
    }

    pub async fn overview(&self) -> Result<Overview, String> {
        self.get(&agentbench_core::overview_list_path()).await
    }

    pub async fn sessions(&self) -> Result<Vec<Session>, String> {
        self.get("/api/sessions").await
    }

    pub async fn session(&self, id: SessionId) -> Result<Session, String> {
        self.get(&format!("/api/sessions/{id}")).await
    }

    pub async fn messages(&self, id: SessionId, after: Id) -> Result<Vec<Message>, String> {
        self.get(&format!("/api/sessions/{id}/messages?after={after}")).await
    }

    pub async fn changes(&self, since: Id) -> Result<Id, String> {
        #[derive(serde::Deserialize)]
        struct Changes {
            cursor: Id,
        }
        let r = self
            .request(reqwest::Method::GET, &format!("/api/changes?since={since}&wait={WATCH_WAIT}"))
            .send()
            .await
            .map_err(|e| reason(&e))?;
        Ok(read::<Changes>(r).await?.cursor)
    }

    pub async fn create(&self, new: &NewSession) -> Result<Session, String> {
        read(self.post("/api/sessions", Some(new)).await?).await
    }

    pub async fn send(&self, id: SessionId, text: &str) -> Result<(), String> {
        let body = SendMessage { text: text.to_string(), attachments: Vec::new(), voice: false, reply_to: None, client_id: None };
        done(self.post(&format!("/api/sessions/{id}/messages"), Some(&body)).await?).await
    }

    pub async fn submit(&self, id: SessionId, body: &SendMessage) -> Result<agentbench_core::SendAck, (String, bool)> {
        let r = self.post(&format!("/api/sessions/{id}/messages"), Some(body)).await.map_err(|e| (e, true))?;
        read(r).await.map_err(|e| (e, false))
    }

    pub async fn answer(
        &self,
        id: SessionId,
        question: &str,
        answers: &[String],
    ) -> Result<(), String> {
        let body = Answer {
            question: question.to_string(),
            answer: answers.join(", "),
            answers: answers.to_vec(),
        };
        done(self.post(&format!("/api/sessions/{id}/answer"), Some(&body)).await?).await
    }

    pub async fn decide(&self, id: &str, choice: usize) -> Result<(), String> {
        let body = agentbench_core::Decide { choice, reason: String::new() };
        done(self.post(&format!("/api/approvals/{id}"), Some(&body)).await?).await
    }

    pub async fn interrupt(&self, id: SessionId) -> Result<(Vec<String>, Vec<String>), String> {
        let r = self.post::<()>(&format!("/api/sessions/{id}/interrupt"), None).await?;
        let r = read::<agentbench_core::Interrupted>(r).await?;
        Ok((r.queued, r.queued_ids))
    }

    pub async fn rewind(&self, id: SessionId, message_id: Id, text: &str) -> Result<usize, String> {
        let body = serde_json::json!({
            "message_id": message_id,
            "text": if text.is_empty() { None } else { Some(text) },
            "attachments": [],
            "keep_attachments": !text.is_empty(),
        });
        let r = self
            .post::<serde_json::Value>(&format!("/api/sessions/{id}/rewind"), Some(&body))
            .await?;
        Ok(read::<serde_json::Value>(r).await?["rewound"].as_u64().unwrap_or_default() as usize)
    }

    pub async fn discard_message(&self, id: SessionId, client_id: &str) -> Result<(), String> {
        let r = self
            .request(reqwest::Method::DELETE, &format!("/api/sessions/{id}/messages/{client_id}"))
            .send()
            .await
            .map_err(|e| reason(&e))?;
        done(r).await
    }

    pub async fn delete(&self, id: SessionId) -> Result<(), String> {
        let r = self
            .request(reqwest::Method::DELETE, &format!("/api/sessions/{id}"))
            .send()
            .await
            .map_err(|e| reason(&e))?;
        done(r).await
    }
}
