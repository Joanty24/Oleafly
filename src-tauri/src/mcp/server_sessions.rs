//! Client sessions live for one HTTP listener. The bearer token authenticates
//! the client, while Mcp-Session-Id selects its own project and never a path.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;
use tokio::sync::{Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

pub(super) const HEADER: &str = "mcp-session-id";
const LIMIT: usize = 256;

pub(super) type Selection = Arc<RwLock<Option<String>>>;
type SessionTable = HashMap<String, (Instant, Selection)>;

pub(super) enum Access<'a> {
    Call(RwLockReadGuard<'a, Option<String>>),
    Switch(RwLockWriteGuard<'a, Option<String>>),
}

impl<'a> Access<'a> {
    pub(super) fn acquire(session: &'a Selection, switching: bool) -> Option<Self> {
        if switching {
            session.try_write().ok().map(Self::Switch)
        } else {
            session.try_read().ok().map(Self::Call)
        }
    }

    pub(super) fn project(&self) -> Option<String> {
        match self {
            Self::Call(read) => (**read).clone(),
            Self::Switch(write) => (**write).clone(),
        }
    }

    pub(super) fn writable(&mut self) -> Option<&mut Option<String>> {
        match self {
            Self::Call(_) => None,
            Self::Switch(write) => Some(write),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Sessions(Arc<Mutex<SessionTable>>);

impl Sessions {
    pub(super) async fn create(&self, project: Option<String>) -> Option<String> {
        let mut sessions = self.0.lock().await;
        // A terminated client might never send DELETE. Only reclaim entries
        // with no live request and never reuse a previous session ID.
        if sessions.len() >= LIMIT {
            let oldest = sessions
                .iter()
                .filter(|(_, (_, project))| Arc::strong_count(project) == 1)
                .min_by_key(|(_, (time, _))| *time)
                .map(|(key, _)| key.clone())?;
            sessions.remove(&oldest);
        }
        let id = crate::secrets::generate_mcp_token();
        sessions.insert(id.clone(), (Instant::now(), Arc::new(RwLock::new(project))));
        Some(id)
    }

    pub(super) async fn get(&self, id: &str) -> Option<Selection> {
        let mut sessions = self.0.lock().await;
        let (time, selection) = sessions.get_mut(id)?;
        *time = Instant::now();
        Some(selection.clone())
    }

    pub(super) async fn remove(&self, id: &str) -> bool {
        self.0.lock().await.remove(id).is_some()
    }
}

// Commit a selection only from the successful, approved renderer reply.
// Never use the requested id alone, or treat a note as a project switch.
pub(super) fn opened_project(name: &str, arguments: &Value, result: &Value) -> Option<String> {
    if result.get("isError") == Some(&Value::Bool(true)) {
        return None;
    }
    let body: Value = serde_json::from_str(result.pointer("/content/0/text")?.as_str()?).ok()?;
    let id = match name {
        "open_project"
            if body["success"] == true
                && body["opened_in"] != "notes"
                && body["project_id"] == arguments["project_id"] =>
        {
            body["project_id"].as_str()?
        }
        "open_overleaf_live" if body["error"].is_null() => body["projectId"].as_str()?,
        _ => return None,
    };
    crate::paths::validate_project_id(id).ok()?;
    Some(id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn concurrent_switches_are_exclusive_only_within_the_same_session() {
        let sessions = Sessions::default();
        let a = sessions.create(Some("paper".into())).await.unwrap();
        let b = sessions.create(None).await.unwrap();
        let first = sessions.get(&a).await.unwrap();
        let second = sessions.get(&b).await.unwrap();
        let mut reading = Access::acquire(&first, false).unwrap();
        assert!(reading.writable().is_none());
        assert!(Access::acquire(&sessions.get(&a).await.unwrap(), true).is_none());
        let mut opening = Access::acquire(&second, true).unwrap();
        assert!(Access::acquire(&second, false).is_none());
        *opening.writable().unwrap() = Some("thesis".into());
        drop(opening);
        assert_eq!(reading.project().as_deref(), Some("paper"));
        assert_eq!(second.read().await.as_deref(), Some("thesis"));
        assert!(sessions.remove(&a).await);
        assert!(sessions.get(&a).await.is_none());
        assert!(sessions.get(&b).await.is_some());
    }

    #[tokio::test]
    async fn abandoned_sessions_are_bounded_without_evicting_active_requests() {
        let sessions = Sessions::default();
        let first = sessions.create(None).await.unwrap();
        let _active = sessions.get(&first).await.unwrap();
        for _ in 0..LIMIT {
            sessions.create(None).await.unwrap();
        }
        assert_eq!(sessions.0.lock().await.len(), LIMIT);
        assert!(sessions.get(&first).await.is_some());
    }

    #[test]
    fn only_a_confirmed_matching_project_changes_the_binding() {
        let args = json!({"project_id":"a"});
        let reply = |body: Value| json!({"content":[{"text":body.to_string()}]});
        let check = |value: &Value| opened_project("open_project", &args, value);
        let mut ok = reply(json!({"success":true,"project_id":"a"}));
        assert_eq!(check(&ok).as_deref(), Some("a"));
        ok["isError"] = json!(true);
        assert_eq!(check(&ok), None);
        for body in [
            json!({"declined":true}),
            json!({"success":true,"project_id":"b"}),
            json!({"success":true,"project_id":"a","opened_in":"notes"}),
        ] {
            assert_eq!(check(&reply(body)), None);
        }
    }
}
