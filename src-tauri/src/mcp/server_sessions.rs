//! Client sessions live for one HTTP listener. The bearer token authenticates
//! the client, while Mcp-Session-Id selects its own project and never a path.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::{Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

pub(super) const HEADER: &str = "mcp-session-id";
const LIMIT: usize = 256;
const SESSION_IDLE: Duration = Duration::from_secs(30 * 60);

// Axum creates this value once per accepted TCP connection. Old HTTP/1
// clients may ignore the session header, but can keep their initialized
// connection. Never identify an agent by IP, user agent or bearer token.
#[derive(Clone, Default)]
pub(super) struct Connection(Arc<Binding>);
type Binding = std::sync::Mutex<Option<String>>;

impl
    axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, tokio::net::TcpListener>>
    for Connection
{
    fn connect_info(_: axum::serve::IncomingStream<'_, tokio::net::TcpListener>) -> Self {
        Self::default()
    }
}

impl Connection {
    pub(super) fn remember(&self, id: Option<String>) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = id;
    }

    pub(super) fn legacy_id(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

pub(super) type Selection = Arc<RwLock<Option<String>>>;
enum Transport {
    Negotiating,
    Explicit,
    Legacy(std::sync::Weak<Binding>),
}

struct Session {
    last_used: Instant,
    selection: Selection,
    ended: bool,
    transport: Transport,
}

impl Session {
    fn active(&self) -> bool {
        Arc::strong_count(&self.selection) > 1
    }

    fn expired(&self, now: Instant) -> bool {
        self.ended
            || matches!(&self.transport, Transport::Legacy(socket) if socket.strong_count() == 0)
            || (!self.active() && now.duration_since(self.last_used) >= SESSION_IDLE)
    }
}

type SessionTable = HashMap<String, Session>;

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
                .filter(|(_, session)| !session.active())
                .min_by_key(|(_, session)| session.last_used)
                .map(|(key, _)| key.clone())?;
            sessions.remove(&oldest);
        }
        let id = crate::secrets::generate_mcp_token();
        sessions.insert(
            id.clone(),
            Session {
                last_used: Instant::now(),
                selection: Arc::new(RwLock::new(project)),
                ended: false,
                transport: Transport::Negotiating,
            },
        );
        Some(id)
    }

    pub(super) async fn get(&self, id: &str) -> Option<Selection> {
        self.lookup(id, None).await
    }

    pub(super) async fn legacy(&self, id: &str, connection: &Connection) -> Option<Selection> {
        if connection.legacy_id().as_deref() != Some(id) {
            return None;
        }
        self.lookup(id, Some(connection)).await
    }

    async fn lookup(&self, id: &str, connection: Option<&Connection>) -> Option<Selection> {
        let mut sessions = self.0.lock().await;
        let session = sessions.get_mut(id)?;
        let now = Instant::now();
        if session.expired(now) {
            return None;
        }
        // A modern client can use the header on a different socket. Do
        // not let the original socket keep implicit access in that case.
        session.transport = match connection {
            Some(_) if matches!(session.transport, Transport::Explicit) => return None,
            Some(socket) => Transport::Legacy(Arc::downgrade(&socket.0)),
            None => Transport::Explicit,
        };
        session.last_used = now;
        Some(session.selection.clone())
    }

    pub(super) async fn remove(&self, id: &str) -> bool {
        let mut sessions = self.0.lock().await;
        let Some(session) = sessions.get_mut(id) else {
            return false;
        };
        if session.expired(Instant::now()) {
            return false;
        }
        // A DELETE racing a compile must not make its editor disposable.
        session.ended = true;
        true
    }

    pub(super) async fn end_all(&self) {
        for session in self.0.lock().await.values_mut() {
            session.ended = true;
        }
    }

    // Keep the table locked while the caller marks idle editors. A selection
    // in progress may be about to bind any project, so defer that sweep.
    pub(super) async fn with_projects<T>(
        &self,
        f: impl FnOnce(&std::collections::HashSet<String>) -> T,
    ) -> Option<T> {
        let mut sessions = self.0.lock().await;
        let now = Instant::now();
        sessions.retain(|_, session| session.active() || !session.expired(now));
        let mut projects = std::collections::HashSet::new();
        for session in sessions.values() {
            if let Some(id) = session.selection.try_read().ok()?.as_ref() {
                projects.insert(id.clone());
            }
        }
        Some(f(&projects))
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
    async fn legacy_selection_is_private_to_one_socket_and_ends_on_disconnect() {
        let sessions = Sessions::default();
        let a = Connection::default();
        let b = Connection::default();
        let id = sessions.create(Some("paper".into())).await.unwrap();
        a.remember(Some(id.clone()));
        assert_eq!(a.clone().legacy_id(), Some(id.clone()));
        assert_eq!(b.legacy_id(), None);
        assert!(sessions.legacy(&id, &b).await.is_none());
        let selection = sessions.legacy(&id, &a).await.unwrap();
        assert_eq!(selection.read().await.as_deref(), Some("paper"));
        drop(a);
        assert_eq!(
            sessions.with_projects(|ids| ids.contains("paper")).await,
            Some(true)
        );
        drop(selection);
        assert_eq!(
            sessions.with_projects(|ids| ids.is_empty()).await,
            Some(true)
        );
        assert!(sessions.get(&id).await.is_none());
    }

    #[tokio::test]
    async fn explicit_id_disables_implicit_use_and_expired_ids_do_not_rebind() {
        let sessions = Sessions::default();
        let id = sessions.create(None).await.unwrap();
        let socket = Connection::default();
        socket.remember(Some(id.clone()));
        assert!(sessions.get(&id).await.is_some());
        assert!(sessions.legacy(&id, &socket).await.is_none());
        sessions.0.lock().await.get_mut(&id).unwrap().last_used -= SESSION_IDLE;
        assert!(sessions.get(&id).await.is_none());
    }

    #[tokio::test]
    async fn cleanup_waits_for_switches_and_the_last_session_or_live_call() {
        let sessions = Sessions::default();
        let a = sessions.create(Some("paper".into())).await.unwrap();
        let b = sessions.create(Some("paper".into())).await.unwrap();
        let active = sessions.get(&b).await.unwrap();
        let switch = Access::acquire(&active, true).unwrap();
        assert_eq!(sessions.with_projects(|_| ()).await, None);
        drop(switch);
        assert!(sessions.remove(&a).await);
        assert_eq!(
            sessions.with_projects(|ids| ids.contains("paper")).await,
            Some(true)
        );
        sessions.end_all().await;
        assert_eq!(
            sessions.with_projects(|ids| ids.contains("paper")).await,
            Some(true)
        );
        drop(active);
        assert_eq!(
            sessions.with_projects(|ids| ids.is_empty()).await,
            Some(true)
        );
    }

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
