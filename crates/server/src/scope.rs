use agent_native::secrets::{Guarded, guard};
use agentbench_core::{Id, SessionId};

const PREFIX: &str = "abs.";

fn sign(server_token: &str, session: SessionId) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, server_token.as_bytes());
    let tag = ring::hmac::sign(&key, session.to_string().as_bytes());
    tag.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

pub fn mint(server_token: &str, session: SessionId) -> String {
    if server_token.is_empty() {
        return String::new();
    }
    let token = format!("{PREFIX}{session}.{}", sign(server_token, session));
    guard(Guarded::ServerToken, server_token);
    guard(Guarded::SessionToken, &token);
    token
}

pub fn verify(server_token: &str, given: &str) -> Option<SessionId> {
    let rest = given.trim().strip_prefix(PREFIX)?;
    let (id, tag) = rest.split_once('.')?;
    let session: SessionId = id.parse().ok()?;
    let want = sign(server_token, session);
    let mut acc = want.len() ^ tag.len();
    for (a, b) in want.bytes().zip(tag.bytes()) {
        acc |= (a ^ b) as usize;
    }
    (acc == 0 && !server_token.is_empty()).then_some(session)
}

pub fn issue_id_in(path: &str) -> Option<Id> {
    path.strip_prefix("/api/issues/")?.split('/').next()?.parse().ok()
}

pub fn project_id_in(path: &str) -> Option<Id> {
    path.strip_prefix("/api/projects/")?.split('/').next()?.parse().ok()
}

pub fn session_id_in(path: &str) -> Option<SessionId> {
    path.strip_prefix("/api/sessions/")?.split('/').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minted_token_verifies_only_under_its_server_token() {
        let id = SessionId(uuid::Uuid::new_v4());
        let t = mint("secret", id);
        assert_eq!(verify("secret", &t), Some(id));
        assert_eq!(verify("other", &t), None);
        assert_eq!(verify("secret", "secret"), None);
        assert_eq!(verify("", &mint("", id)), None);
        let mut bad = t.clone();
        bad.pop();
        bad.push('0');
        assert!(verify("secret", &bad).is_none() || bad == t);
    }
}
