// Errors in this module are already-built HTTP responses that the caller
// returns unchanged - the ordinary axum shape, where the response *is* the
// error. clippy::result_large_err measures that Err variant at 128 bytes and
// asks for a Box, but the value is unwrapped and returned on the very next
// line, so boxing would add an allocation to every rejected request and buy
// nothing. Scoped to this module rather than configured workspace-wide, so a
// genuinely oversized error elsewhere still gets caught.
#![allow(clippy::result_large_err)]

use super::sessions::{self, Selection, Sessions};
use super::{
    acquire_request_slot, admission_is_current, json, native_completion_is_reportable, oneshot,
    register_pending, renderer_session_is_fresh, rpc_error, rpc_result, rpc_tool_error, to_bytes,
    tool_call_cancelled_payload, AppHandle, Body, Bytes, Duration, Emitter, HeaderMap,
    IntoResponse, Json, Manager, McpState, Ordering, PendingReply, Request, Response, RpcOutcome,
    State, StatusCode, Value, CALL_TIMEOUT, INSTRUCTIONS, MAX_ACTIVITY_TOOL_NAME_CHARS,
    MAX_REQUEST_BODY_BYTES, REQUEST_BODY_TIMEOUT,
};
use crate::project_windows;
use axum::Extension;

pub(super) async fn collect_body_limited(body: Body, limit: usize) -> Result<Bytes, StatusCode> {
    collect_body_limited_with_timeout(body, limit, REQUEST_BODY_TIMEOUT).await
}

pub(super) async fn collect_body_limited_with_timeout(
    body: Body,
    limit: usize,
    timeout: Duration,
) -> Result<Bytes, StatusCode> {
    tokio::time::timeout(timeout, to_bytes(body, limit))
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn authorized(headers: &HeaderMap, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let Some(v) = headers.get("authorization").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some(presented) = v.strip_prefix("Bearer ") else {
        return false;
    };
    constant_time_eq(presented.as_bytes(), token.as_bytes())
}

pub fn origin_allowed(headers: &HeaderMap) -> bool {
    headers.get("origin").is_none()
}

pub fn host_allowed(headers: &HeaderMap) -> bool {
    let Some(h) = headers.get("host").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let (host, port) = if let Some(rest) = h.strip_prefix('[') {
        let Some((host, suffix)) = rest.split_once(']') else {
            return false;
        };
        let port = if suffix.is_empty() {
            None
        } else if let Some(port) = suffix.strip_prefix(':') {
            Some(port)
        } else {
            return false;
        };
        (host, port)
    } else {
        h.split_once(':')
            .map_or((h, None), |(host, port)| (host, Some(port)))
    };
    let port_allowed = match port {
        None => true,
        Some(port) => {
            !port.is_empty()
                && port.bytes().all(|byte| byte.is_ascii_digit())
                && port.parse::<u16>().is_ok()
        }
    };
    port_allowed && (matches!(host, "127.0.0.1" | "::1") || host.eq_ignore_ascii_case("localhost"))
}

pub(super) fn effective_policy(config: Option<(String, bool)>) -> (String, bool) {
    config.unwrap_or_else(|| ("ask".to_string(), true))
}

pub(super) fn tool_disabled_by_read_only(read_only: bool, name: &str) -> bool {
    read_only && crate::mcp::native::is_mutating(name)
}

pub(super) fn bounded_activity_tool_name(name: &str) -> String {
    name.chars().take(MAX_ACTIVITY_TOOL_NAME_CHARS).collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ToolRoute {
    Native,
    Renderer,
    RejectNoRenderer,
}

pub(super) fn tool_route(name: &str, policy: &str, renderer_is_fresh: bool) -> ToolRoute {
    if crate::mcp::native::handles(name, policy) {
        ToolRoute::Native
    } else if renderer_is_fresh {
        ToolRoute::Renderer
    } else {
        ToolRoute::RejectNoRenderer
    }
}

struct NativeActivity {
    app: AppHandle,
    activity_id: String,
    epoch: u64,
    name: String,
    started: bool,
    finished: bool,
}

impl NativeActivity {
    fn start(app: &AppHandle, state: &McpState, epoch: u64, name: &str) -> Self {
        let activity_id = state.call_seq.fetch_add(1, Ordering::Relaxed).to_string();
        let name = bounded_activity_tool_name(name);
        let started = app
            .emit(
                "mcp:native-tool-started",
                json!({
                    "activityId": activity_id,
                    "epoch": epoch,
                    "name": name,
                }),
            )
            .is_ok();
        Self {
            app: app.clone(),
            activity_id,
            epoch,
            name,
            started,
            finished: false,
        }
    }

    fn finish(&mut self, ok: bool, cancelled: bool) {
        if self.finished {
            return;
        }
        if self.started {
            let _ = self.app.emit(
                "mcp:native-tool-finished",
                json!({
                    "activityId": self.activity_id,
                    "epoch": self.epoch,
                    "name": self.name,
                    "ok": ok,
                    "cancelled": cancelled,
                }),
            );
        }
        let _ = crate::project::append_app_log(format!(
            "[mcp] {} {}",
            self.name,
            if ok { "ok" } else { "error" }
        ));
        self.finished = true;
    }
}

impl Drop for NativeActivity {
    fn drop(&mut self) {
        self.finish(false, true);
    }
}

pub(super) async fn mcp_delete(
    State(app): State<AppHandle>,
    Extension(sessions): Extension<Sessions>,
    axum::extract::ConnectInfo(connection): axum::extract::ConnectInfo<sessions::Connection>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authenticate_request(&app.state::<McpState>(), &headers).await {
        return response;
    }
    connection.remember(None);
    let Some(id) = headers.get(sessions::HEADER).and_then(|v| v.to_str().ok()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if sessions.remove(id).await {
        StatusCode::NO_CONTENT.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

pub(super) async fn mcp_post(
    State(app): State<AppHandle>,
    Extension(sessions): Extension<Sessions>,
    axum::extract::ConnectInfo(connection): axum::extract::ConnectInfo<sessions::Connection>,
    request: Request,
) -> Response {
    let state = app.state::<McpState>();
    let (epoch, renderer_session) = match authenticate_request(&state, request.headers()).await {
        Ok(admission) => admission,
        Err(response) => return response,
    };
    let _request_slot = match acquire_request_slot(&state) {
        Ok(permit) => permit,
        Err(()) => {
            return status_response(
                StatusCode::TOO_MANY_REQUESTS,
                "too many concurrent MCP requests",
            )
        }
    };
    let select = request
        .headers()
        .get("x-oleafly-project-mode")
        .is_some_and(|mode| mode == "select");
    let selection = if let Some(header) = request.headers().get(sessions::HEADER) {
        // Once the client uses explicit IDs, never fall back to a previous
        // selection on a pooled connection, even if an ID is invalid.
        connection.remember(None);
        let Some(selection) = sessions.get(header.to_str().unwrap_or_default()).await else {
            return status_response(
                StatusCode::NOT_FOUND,
                "MCP session expired. Reconnect and verify the project.",
            );
        };
        Some(selection)
    } else {
        None
    };
    let message = match parse_request(request).await {
        Ok(message) => message,
        Err(response) => return response,
    };
    let selection = if message["method"] == "initialize" {
        connection.remember(None);
        selection
    } else if let (None, Some(id)) = (&selection, connection.legacy_id()) {
        let Some(session) = sessions.legacy(&id, &connection).await else {
            return status_response(
                StatusCode::NOT_FOUND,
                "MCP session expired. Initialize again and verify the project.",
            );
        };
        Some(session)
    } else {
        selection
    };
    let outcome = match dispatch_authenticated(&state, epoch, &message).await {
        Ok(outcome) => outcome,
        Err(response) => return response,
    };
    match outcome {
        RpcOutcome::Reply(v) if message["method"] == "initialize" && v.get("result").is_some() => {
            // On-demand clients can choose a library project without inheriting
            // another agent's project. Read-only clients cannot call open_project.
            let project = if select
                && state
                    .registry
                    .lock()
                    .await
                    .iter()
                    .any(|tool| tool.name == "open_project")
            {
                None
            } else {
                state
                    .active_project
                    .lock()
                    .await
                    .clone()
                    .filter(|id| project_windows::settled_owner(id).is_some())
            };
            let Some(id) = sessions.create(project).await else {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            };
            connection.remember(Some(id.clone()));
            ([(sessions::HEADER, id)], Json(v)).into_response()
        }
        RpcOutcome::Reply(v) => (StatusCode::OK, Json(v)).into_response(),
        RpcOutcome::Accepted => StatusCode::ACCEPTED.into_response(),
        RpcOutcome::ForwardCall {
            id,
            name,
            arguments,
        } => {
            // The CLI probes get_status before deciding whether to bridge.
            // A missing/invalid session must never redirect a tool to the UI.
            let session = match selection {
                Some(session) => session,
                None if name == "get_status" => Selection::new(tokio::sync::RwLock::new(
                    state.active_project.lock().await.clone(),
                )),
                None => {
                    return status_response(
                        StatusCode::BAD_REQUEST,
                        "Initialize MCP on this connection or return Mcp-Session-Id. For clients without persistent HTTP, use oleafly mcp --bridge launch.",
                    )
                }
            };
            let call = ToolCall {
                epoch,
                renderer_session,
                id,
                name,
                arguments,
            };
            handle_forward_call(&app, &state, call, session).await
        }
    }
}

fn status_response(status: StatusCode, message: &'static str) -> Response {
    (status, message).into_response()
}

fn json_rpc_error(id: Value, message: &str) -> Response {
    (StatusCode::OK, Json(rpc_error(id, -32000, message))).into_response()
}

pub(super) fn linked_exposure_refusal(
    exposure: crate::trust::McpExposure,
    name: &str,
) -> Option<&'static str> {
    match exposure {
        crate::trust::McpExposure::Full => None,
        crate::trust::McpExposure::ReadOnly => crate::mcp::native::is_mutating(name)
            .then_some("Oleafly shares folders opened in place with MCP clients as read-only."),
        crate::trust::McpExposure::Closed => {
            Some("This folder is not trusted in Oleafly, so MCP clients cannot use it.")
        }
    }
}

pub(super) fn json_tool_error(id: Value, message: &str) -> Response {
    let message = crate::app_error::english_error(message);
    (StatusCode::OK, Json(rpc_tool_error(id, &message))).into_response()
}

async fn authenticate_request(
    state: &McpState,
    headers: &HeaderMap,
) -> Result<(u64, u64), Response> {
    if !host_allowed(headers) || !origin_allowed(headers) {
        return Err(status_response(StatusCode::FORBIDDEN, "forbidden"));
    }
    let token = state.token.lock().await;
    let Some(token) = token.as_deref() else {
        return Err(status_response(StatusCode::UNAUTHORIZED, "unauthorized"));
    };
    if !authorized(headers, token) {
        return Err(status_response(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    let epoch = state.epoch.load(Ordering::Acquire);
    let renderer_session = state.active_renderer_session.load(Ordering::Acquire);
    if !admission_is_current(epoch, epoch, state.published_epoch.load(Ordering::Acquire)) {
        return Err(status_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "MCP server is not ready. Retry shortly.",
        ));
    }
    Ok((epoch, renderer_session))
}

async fn parse_request(request: Request) -> Result<Value, Response> {
    let body = collect_body_limited(request.into_body(), MAX_REQUEST_BODY_BYTES)
        .await
        .map_err(|status| match status {
            StatusCode::REQUEST_TIMEOUT => status_response(status, "MCP request body timed out"),
            _ => status_response(status, "MCP request body is too large"),
        })?;
    let message: Value = serde_json::from_slice(&body).map_err(|_| {
        (
            StatusCode::OK,
            Json(rpc_error(Value::Null, -32700, "parse error")),
        )
            .into_response()
    })?;
    if message.is_array() {
        return Err((
            StatusCode::OK,
            Json(rpc_error(
                Value::Null,
                -32600,
                "batch requests not supported",
            )),
        )
            .into_response());
    }
    Ok(message)
}

async fn dispatch_authenticated(
    state: &McpState,
    epoch: u64,
    message: &Value,
) -> Result<RpcOutcome, Response> {
    let _token = state.token.lock().await;
    if !admission_is_current(
        epoch,
        state.epoch.load(Ordering::Acquire),
        state.published_epoch.load(Ordering::Acquire),
    ) {
        return Err(status_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "MCP request authorization changed. Retry with current credentials.",
        ));
    }
    let tools = state.registry.lock().await.clone();
    let server = crate::mcp::protocol::ServerInfo {
        name: "oleafly",
        title: "Oleafly",
        version: env!("CARGO_PKG_VERSION"),
    };
    Ok(crate::mcp::protocol::dispatch_with(
        message,
        &tools,
        INSTRUCTIONS,
        &server,
    ))
}

pub(super) const DENIED_BY_RULES: &str = "This tool is denied for this project in approvals.toml.";

pub(super) fn denied_by_rules(
    rules_root: Option<&std::path::Path>,
    project_id: &str,
    name: &str,
) -> bool {
    rules_root.is_none_or(|root| {
        crate::approvals::effective_decision_for(root, project_id, name)
            == Some(crate::approvals::ToolDecision::Deny)
    })
}

pub(super) async fn forward_route(
    state: &McpState,
    renderer_session: u64,
    name: &str,
    config: Option<(String, bool)>,
    rules_root: Option<std::path::PathBuf>,
    checked: Option<String>,
) -> Result<(ToolRoute, Option<String>), &'static str> {
    let (policy, read_only) = effective_policy(config);
    if tool_disabled_by_read_only(read_only, name) {
        return Err("tool disabled by read-only mode");
    }
    if let Some(project) = checked.clone() {
        let needs_project = crate::mcp::native::needs_project(name);
        let tool = name.to_owned();
        let (exposure, denied) = tokio::task::spawn_blocking(move || {
            (
                needs_project.then(|| crate::trust::mcp_exposure(&project)),
                denied_by_rules(rules_root.as_deref(), &project, &tool),
            )
        })
        .await
        .unwrap_or((Some(crate::trust::McpExposure::Closed), true));
        if let Some(message) = exposure.and_then(|exposure| linked_exposure_refusal(exposure, name))
        {
            return Err(message);
        }
        if denied {
            return Err(DENIED_BY_RULES);
        }
    }
    let route = tool_route(
        name,
        &policy,
        renderer_session_is_fresh(state, renderer_session),
    );
    Ok((route, checked))
}

struct ToolCall {
    epoch: u64,
    renderer_session: u64,
    id: Value,
    name: String,
    arguments: Value,
}

fn unselected_status(id: Value, read_only: bool) -> Response {
    let next = if read_only {
        "Read-only mode. Ask the user to open the intended project in Oleafly and reconnect."
    } else {
        "Call list_projects. Ask if the choice is unclear. Use open_project with the chosen id as project_id, then verify with get_status."
    };
    let status = json!({"app_version": env!("CARGO_PKG_VERSION"), "project_id":null,
        "engine": null, "main_doc": null, "compile_status":"idle", "next_step":next});
    Json(rpc_result(
        id,
        json!({"content":[{"type":"text","text":status.to_string()}]}),
    ))
    .into_response()
}

async fn handle_forward_call(
    app: &AppHandle,
    state: &McpState,
    call: ToolCall,
    session: Selection,
) -> Response {
    // Never queue a call behind a switch: the caller may still mean the
    // previous project. Other sessions have independent locks.
    let switching = matches!(call.name.as_str(), "open_project" | "open_overleaf_live");
    let Some(mut selection) = sessions::Access::acquire(&session, switching) else {
        return json_tool_error(
            call.id,
            "Project selection is busy. Wait for pending calls and check get_status.",
        );
    };
    let project = selection.project();
    let config = tokio::task::spawn_blocking(|| {
        crate::config::read_config().map(|cfg| (cfg.mcp_approval_policy, cfg.mcp_read_only))
    })
    .await
    .ok()
    .and_then(|read| read.ok());
    let owner = project.as_deref().and_then(project_windows::settled_owner);
    if call.name == "get_status" && owner.is_none() {
        return unselected_status(call.id, effective_policy(config).1);
    }
    if owner.is_none()
        && crate::mcp::native::needs_project(&call.name)
        && !matches!(
            call.name.as_str(),
            "list_projects" | "open_project" | "toggle_theme"
        )
    {
        return json_tool_error(call.id, "No selected project is open for this session. Check get_status, then use list_projects and open_project to select it again. In read-only mode reopen the project and reconnect.");
    }
    let rules_root = crate::paths::oleafly_root().ok();
    let (route, checked_project) = match forward_route(
        state,
        call.renderer_session,
        &call.name,
        config,
        rules_root,
        project,
    )
    .await
    {
        Ok(routed) => routed,
        Err(message) => return json_tool_error(call.id, message),
    };
    match route {
        ToolRoute::Native => {
            run_native_call(
                app,
                state,
                call.epoch,
                call.id,
                call.name,
                call.arguments,
                checked_project,
            )
            .await
        }
        ToolRoute::Renderer => {
            let Some(window) = owner.or_else(project_windows::lead) else {
                return json_tool_error(call.id, "No Oleafly window is available.");
            };
            let guard = if switching
                || !crate::mcp::native::needs_project(&call.name)
                || matches!(call.name.as_str(), "list_projects" | "toggle_theme")
            {
                None
            } else {
                checked_project
            };
            forward_to_renderer(app, state, call, window, guard, selection.writable()).await
        }
        ToolRoute::RejectNoRenderer => json_tool_error(
            call.id,
            "this tool requires an active Oleafly window and user approval",
        ),
    }
}

async fn run_native_call(
    app: &AppHandle,
    state: &McpState,
    epoch: u64,
    id: Value,
    name: String,
    arguments: Value,
    checked_project: Option<String>,
) -> Response {
    let mut activity = NativeActivity::start(app, state, epoch, &name);
    let outcome = if crate::mcp::native::needs_project(&name) {
        match crate::mcp::native::resolve_project(&arguments, checked_project) {
            Ok(project_id) => {
                let pdf = crate::research_tasks::pdf_text::AppPdfText { app: app.clone() };
                let result =
                    crate::mcp::native::call(&project_id, &name, &arguments, Some(&pdf)).await;
                (Some(project_id), result)
            }
            Err(error) => (None, Err(error)),
        }
    } else {
        let result = crate::mcp::native::call("", &name, &arguments, None).await;
        (Some(String::new()), result)
    };
    let succeeded = matches!(&outcome, (Some(_), Ok(_)));
    let changed = matches!(&outcome, (Some(_), Ok(result)) if result.change.is_some());
    let reportable = native_completion_is_reportable(
        state.epoch.load(Ordering::Acquire) == epoch,
        succeeded,
        changed,
    );
    activity.finish(succeeded && reportable, !reportable);
    if !reportable {
        return json_rpc_error(id, "MCP request was revoked before the tool call completed");
    }
    native_call_response(app, id, outcome)
}

fn native_call_response(
    app: &AppHandle,
    id: Value,
    outcome: (
        Option<String>,
        Result<crate::mcp::native::CallOutcome, String>,
    ),
) -> Response {
    match outcome {
        (Some(project_id), Ok(outcome)) => {
            if let Some(change) = outcome.change {
                let paths = match change["kind"].as_str() {
                    Some("rename") => vec![change["from"].clone(), change["to"].clone()],
                    _ => vec![change["path"].clone()],
                };
                let _ = app.emit(
                    "project:files-changed",
                    json!({
                        "projectId": project_id,
                        "paths": paths,
                        "from": "mcp-native",
                        "change": change,
                    }),
                );
            }
            (StatusCode::OK, Json(rpc_result(id, outcome.result))).into_response()
        }
        (_, Err(error)) => json_tool_error(id, &error),
        (None, Ok(_)) => json_tool_error(id, "project resolution failed"),
    }
}

async fn forward_to_renderer(
    app: &AppHandle,
    state: &McpState,
    call: ToolCall,
    window: String,
    project: Option<String>,
    selection: Option<&mut Option<String>>,
) -> Response {
    let ToolCall {
        epoch,
        renderer_session,
        id,
        name,
        arguments,
    } = call;
    let cancellation_app = app.clone();
    let registration = register_pending(
        state,
        epoch,
        renderer_session,
        &window,
        |call_id| {
            app.emit_to(
                window.as_str(),
                "mcp:tool-call",
                json!({
                    "windowLabel": window,
                    "projectId": project,
                    "callId": call_id,
                    "epoch": epoch,
                    "rendererSession": renderer_session,
                    "name": name,
                    "arguments": arguments,
                }),
            )
            .map_err(|_| "app bridge unavailable".to_string())
        },
        Some(Box::new(move |call_id, epoch, reason| {
            let _ = cancellation_app.emit(
                "mcp:tool-call-cancelled",
                tool_call_cancelled_payload(call_id, epoch, renderer_session, reason),
            );
        })),
    );
    let (receiver, mut registration) = match registration {
        Ok(registration) => registration,
        Err(error) => return json_rpc_error(id, &error),
    };
    let reply = tokio::time::timeout(CALL_TIMEOUT, receiver).await;
    if reply.is_err() {
        registration.mark_timed_out();
    }
    if let (Some(selection), Ok(Ok(PendingReply::Result(result)))) = (selection, &reply) {
        if let Some(project) = sessions::opened_project(&name, &arguments, result) {
            if project_windows::wait_for_owner(&project, std::time::Duration::from_secs(2))
                .await
                .is_err()
            {
                return json_tool_error(
                    id,
                    "The project did not finish opening. Check get_status and retry.",
                );
            }
            *selection = Some(project);
        }
    }
    pending_reply_response(id, reply)
}

fn pending_reply_response(
    id: Value,
    reply: Result<Result<PendingReply, oneshot::error::RecvError>, tokio::time::error::Elapsed>,
) -> Response {
    match reply {
        Ok(Ok(PendingReply::Result(result))) => {
            (StatusCode::OK, Json(rpc_result(id, result))).into_response()
        }
        Ok(Ok(PendingReply::WindowClosed)) => json_tool_error(
            id,
            "The project window closed or reloaded. Check get_status and verify changes before retrying.",
        ),
        Ok(Ok(PendingReply::ServerStopped)) | Ok(Err(_)) => {
            json_rpc_error(id, "MCP server stopped before the tool call completed")
        }
        Ok(Ok(PendingReply::Revoked)) => json_rpc_error(
            id,
            "MCP request authorization was revoked. Retry the tool call.",
        ),
        Err(_) => json_rpc_error(id, "tool call timed out waiting for the app"),
    }
}
