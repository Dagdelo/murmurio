//! Browser requests and engine events share one ordered writer. No database handle
//! or prepared clipboard text is held across an async yield in the web server.
use crate::{
    clipboard::CopyFormat,
    core::{Core, Deletion, Notice, Playback},
    random_id,
};
use anyhow::Result;
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use murmurio_protocol::{Glossary, Settings};
use murmurio_store::Selection;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use std::{
    convert::Infallible,
    sync::mpsc::SyncSender,
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch};

pub struct Call {
    request: Request,
    reply: oneshot::Sender<Response>,
}

impl Call {
    pub fn serve(self, core: &mut Core, epoch: impl Fn() -> Option<u64>) {
        if self.reply.is_closed() {
            return;
        }
        if !core.check_access(epoch()) {
            let _ = self.reply.send(DENIED.into_response());
            return;
        }
        let private = self.request.path != "events" && self.request.path != "session";
        let session = private
            .then(|| core.access.transfer(&self.request.login))
            .flatten();
        let mut response = self
            .request
            .perform(core)
            .unwrap_or_else(|e| e.into_response());
        if !core.check_access(epoch()) {
            response = DENIED.into_response();
        } else if response.status().is_success()
            && let Some(session) = session
        {
            let updates = core.notices.subscribe();
            response = response.map(|body| guarded_body(body, session, updates));
        }
        let _ = self.reply.send(response);
    }
}

fn guarded_body(
    body: Body,
    revoked: watch::Receiver<bool>,
    updates: watch::Receiver<Notice>,
) -> Body {
    use futures_util::StreamExt;
    let privacy = updates.borrow().privacy;
    let opened = Instant::now();
    let packets = futures_util::stream::try_unfold(
        (body.into_data_stream(), Bytes::new(), revoked, updates),
        move |(mut data, mut buffer, end, events)| async move {
            if *end.borrow()
                || end.has_changed().is_err()
                || events.borrow().privacy != privacy
                || opened.elapsed() > Duration::from_secs(20)
            {
                return Err(std::io::Error::other("response no longer authorized"));
            }
            if buffer.is_empty() {
                let Some(chunk) = data.next().await else {
                    return Ok(None);
                };
                buffer = chunk.map_err(std::io::Error::other)?;
            }
            let packet = buffer.split_to(16384.min(buffer.len()));
            Ok(Some((packet, (data, buffer, end, events))))
        },
    );
    Body::from_stream(packets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    #[tokio::test]
    async fn a_stalled_transfer_cannot_outlive_its_login_or_purge() {
        for purge in [false, true] {
            let (revoke, live) = watch::channel(false);
            let (privacy, version) = watch::channel(Notice {
                privacy: 4,
                purge: false,
            });
            let mut stream =
                guarded_body(Body::from(vec![7u8; 65536]), live, version).into_data_stream();
            assert_eq!(stream.next().await.unwrap().unwrap().len(), 16384);
            if purge {
                privacy.send_replace(Notice {
                    privacy: 5,
                    purge: true,
                });
            } else {
                revoke.send_replace(true);
            }
            assert!(stream.next().await.unwrap().is_err());
        }
    }
}

#[derive(Clone)]
struct App {
    host: String,
    origin: String,
    jobs: SyncSender<Call>,
    sources: watch::Receiver<()>,
}

pub fn router(host: String, jobs: SyncSender<Call>, sources: watch::Receiver<()>) -> Router {
    let origin = format!("https://{host}");
    Router::new()
        .fallback(dispatch)
        .layer(DefaultBodyLimit::max(256 * 1024))
        .with_state(App {
            host,
            origin,
            jobs,
            sources,
        })
}

struct Request {
    method: Method,
    path: String,
    login: String,
    playback_id: String,
    body: Bytes,
}

struct Error(StatusCode, &'static str);

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}

const BAD: Error = Error(StatusCode::BAD_REQUEST, "invalid_request");
const STALE: Error = Error(StatusCode::CONFLICT, "stale_request");
const DENIED: Error = Error(StatusCode::UNAUTHORIZED, "access_denied");
const BUSY: Error = Error(StatusCode::SERVICE_UNAVAILABLE, "unavailable");

fn checked<T>(value: Result<T>) -> Result<T, Error> {
    value.map_err(|e| match e.to_string().as_str() {
        "narrow the requested range" | "narrow metrics window" => {
            Error(StatusCode::PAYLOAD_TOO_LARGE, "narrow_range")
        }
        _ => STALE,
    })
}

fn field<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    let mut values = headers.get_all(key).iter();
    let first = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(first)
}

fn static_asset(path: &str) -> Option<Response> {
    let (mime, body) = match path {
        "/" | "/index.html" => (
            "text/html; charset=utf-8",
            include_str!("../../../dashboard/index.html"),
        ),
        "/style.css" => (
            "text/css; charset=utf-8",
            include_str!("../../../dashboard/style.css"),
        ),
        "/app.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../../../dashboard/app.js"),
        ),
        "/live.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../../../dashboard/live.js"),
        ),
        "/metrics.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../../../dashboard/metrics.js"),
        ),
        _ => return None,
    };
    if matches!(path, "/" | "/index.html") && crate::local_mode() {
        let html = body.replacen("<body>", "<body data-local-test>", 1);
        return Some(([("content-type", mime)], html).into_response());
    }
    Some(([("content-type", mime)], body).into_response())
}

async fn dispatch(
    State(app): State<App>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut reply = route(app, method, uri, headers, body)
        .await
        .unwrap_or_else(|e| e.into_response());
    let h = reply.headers_mut();
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    h.insert("content-security-policy",HeaderValue::from_static(
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; media-src blob:; connect-src 'self'; frame-ancestors 'none'; worker-src 'none'; base-uri 'none'; form-action 'self'"));
    reply
}

async fn route(
    mut app: App,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Error> {
    let authority = uri.authority().map(|v| v.as_str());
    let host = field(&headers, "host");
    if host.or(authority) != Some(app.host.as_str())
        || authority.is_some_and(|a| a != app.host)
        || headers.get_all("host").iter().count() > 1
        || uri.query().is_some()
    {
        return Err(Error(StatusCode::MISDIRECTED_REQUEST, "invalid_origin"));
    }
    if (method != Method::GET || headers.contains_key("origin"))
        && field(&headers, "origin") != Some(app.origin.as_str())
    {
        return Err(Error(StatusCode::FORBIDDEN, "invalid_origin"));
    }
    if method == Method::GET
        && let Some(asset) = static_asset(uri.path())
    {
        return Ok(asset);
    }
    let path = uri.path().strip_prefix("/api/v1/").ok_or(BAD)?;
    if path.len() > 192 || path.contains('%') {
        return Err(BAD);
    }
    if matches!(method, Method::POST | Method::PUT)
        && !field(&headers, "content-type")
            .is_some_and(|v| v.split(';').next() == Some("application/json"))
    {
        return Err(BAD);
    }
    let login = field(&headers, "authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if login.len() != 64 && !(method == Method::POST && path == "session") {
        return Err(DENIED);
    }
    let request = Request {
        method,
        path: path.into(),
        login: login.into(),
        body,
        playback_id: field(&headers, "x-playback-id").unwrap_or("").into(),
    };
    if request.method == Method::GET && path == "sources" {
        app.sources.borrow_and_update();
        let discover = Request {
            method: Method::GET,
            path: "@discover".into(),
            login: request.login.clone(),
            body: Bytes::new(),
            playback_id: String::new(),
        };
        let response = app.call(discover).await?;
        if !response.status().is_success() {
            return Ok(response);
        }
        tokio::time::timeout(Duration::from_secs(7), app.sources.changed())
            .await
            .map_err(|_| BUSY)?
            .map_err(|_| BUSY)?;
    } else if request.path.starts_with('@') {
        return Err(BAD);
    }
    app.call(request).await
}

impl App {
    async fn call(&self, request: Request) -> Result<Response, Error> {
        let (reply, rx) = oneshot::channel();
        self.jobs
            .try_send(Call { request, reply })
            .map_err(|_| BUSY)?;
        tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .map_err(|_| BUSY)?
            .map_err(|_| BUSY)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    code: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    version: u64,
    settings: Settings,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GlossaryChange {
    version: u64,
    glossary: Glossary,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FormatChange {
    previous: CopyFormat,
    format: CopyFormat,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    action: String,
    version: u64,
    #[serde(default)]
    confirm_playback_stopped: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delete {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    selected: Vec<Selection>,
}

impl Request {
    fn parse<T: DeserializeOwned>(&self) -> Result<T, Error> {
        serde_json::from_slice(&self.body).map_err(|_| BAD)
    }

    fn perform(self, core: &mut Core) -> Result<Response, Error> {
        let login = self.login.as_str();
        let parts = self.path.split('/').collect::<Vec<_>>();
        if self.method == Method::POST && self.path == "session" {
            let session: Pair = self.parse()?;
            let token = core.access.exchange(&session.code).map_err(|_| DENIED)?;
            return Ok(Json(json!({"token":token})).into_response());
        }
        if !core.access.valid(login) {
            return Err(DENIED);
        }
        let privacy = core.notices.borrow().privacy;
        let value = match (self.method.clone(), parts.as_slice()) {
            (Method::DELETE, ["session"]) => {
                core.logout(login);
                json!({})
            }
            (Method::GET, ["state"]) => core.state().map_err(|_| BUSY)?,
            (Method::GET, ["events"]) => {
                let end = core.access.subscribe(login).ok_or(BUSY)?;
                return Ok(events(core.notices.subscribe(), end));
            }
            (Method::GET, ["@discover"]) => {
                core.discover().map_err(|_| BUSY)?;
                json!({})
            }
            (Method::GET, ["sources"]) => json!({"sources":core.available,"privacy":privacy}),
            (Method::PUT, ["settings"]) => {
                let change: Change = self.parse()?;
                if crate::local_mode() && change.settings.lock_capture {
                    return Err(BAD);
                }
                if change.version != core.policy.version {
                    return Err(STALE);
                }
                checked(core.configure(change.settings))?;
                core.state().map_err(|_| BUSY)?
            }
            (Method::POST, ["control"]) => {
                let control: Control = self.parse()?;
                match control.action.as_str() {
                    "pause" => core.pause().map_err(|_| BUSY)?,
                    "resume" => {
                        if control.version != core.policy.version {
                            return Err(STALE);
                        }
                        if core.playback.is_some() {
                            return Err(Error(StatusCode::CONFLICT, "playback_active"));
                        }
                        if core.playback_unconfirmed && !control.confirm_playback_stopped {
                            return Err(Error(StatusCode::CONFLICT, "playback_unconfirmed"));
                        }
                        core.playback_unconfirmed = false;
                        checked(core.resume())?;
                    }
                    _ => return Err(BAD),
                }
                core.state().map_err(|_| BUSY)?
            }
            (Method::POST, ["history", "search"]) => {
                let result = checked(core.store.history(&self.parse()?))?;
                json!({"rows":result.rows,"next":result.next,"privacy":privacy})
            }
            (Method::POST, ["metrics", "query"]) => {
                let bins = checked(core.store.metrics(&self.parse()?))?;
                json!({"bins":bins,"privacy":privacy})
            }
            (Method::GET, ["glossary"]) => {
                if !core.paused() {
                    return Err(STALE);
                }
                json!({"version":core.policy.version, "glossary":core.policy.glossary})
            }
            (Method::PUT, ["glossary"]) => {
                let mut change: GlossaryChange = self.parse()?;
                if !core.paused() || change.version != core.policy.version {
                    return Err(STALE);
                }
                change.glossary.normalize().map_err(|_| BAD)?;
                core.set_glossary(change.glossary).map_err(|_| BUSY)?;
                core.state().map_err(|_| BUSY)?
            }
            (Method::GET, ["copy-format"]) => json!(core.policy.copy_format),
            (Method::PUT, ["copy-format"]) => {
                let FormatChange {
                    previous,
                    mut format,
                } = self.parse()?;
                if previous != core.policy.copy_format {
                    return Err(STALE);
                }
                format.normalize().map_err(|_| BAD)?;
                core.set_copy_format(format).map_err(|_| BUSY)?;
                json!(core.policy.copy_format)
            }
            (Method::POST, ["copy"]) => checked(core.copies.prepare(
                &mut core.store,
                login,
                self.parse()?,
                &core.policy.copy_format,
            ))?,
            (Method::POST, ["copy", id, "part"]) => {
                checked(core.copies.part(&core.store, login, id, self.parse()?))?
            }
            (Method::POST, ["copy", id, "ack"]) => {
                let result = checked(core.copies.ack(&mut core.store, login, id, self.parse()?))?;
                core.notify();
                result
            }
            (Method::POST, ["deletions", "preview"]) => {
                let Preview { selected } = self.parse()?;
                let result = checked(core.store.preview(&selected))?;
                let id = random_id().map_err(|_| BUSY)?;
                let versions = core.store.versions().map_err(|_| BUSY)?;
                core.deletions.insert(
                    login.to_owned(),
                    Deletion {
                        id: id.clone(),
                        selected,
                        versions,
                        until: Instant::now() + Duration::from_secs(60),
                    },
                );
                json!({"id":id,"start_ms":result.start_ms,"end_ms":result.end_ms,
                    "sources":result.sources,"count":result.count,"clips":result.clips,"privacy":privacy})
            }
            (Method::POST, ["deletions"]) => {
                let Delete { id } = self.parse()?;
                let op = core.deletions.remove(login).ok_or(STALE)?;
                if op.id != id
                    || op.until < Instant::now()
                    || op.versions != core.store.versions().map_err(|_| BUSY)?
                {
                    return Err(STALE);
                }
                let state = checked(core.store.delete(&op.selected))?;
                core.invalidate(state.privacy);
                json!({"privacy":state.privacy,"pending":state.pending_deletes})
            }
            (Method::POST, ["playback"]) => {
                let selection: Selection = self.parse()?;
                if !core.paused() || core.playback.is_some() {
                    return Err(STALE);
                }
                let preview = checked(core.store.preview(std::slice::from_ref(&selection)))?;
                if preview.clips != 1 {
                    return Err(STALE);
                }
                let id = random_id().map_err(|_| BUSY)?;
                core.playback = Some(Playback {
                    login: login.to_owned(),
                    id: id.clone(),
                    selection,
                    privacy,
                    until: Instant::now() + Duration::from_secs(120),
                });
                json!({"id":id,"privacy":privacy})
            }
            (Method::GET, ["turns", id, "audio"]) => {
                let p = core.playback.as_ref().ok_or(STALE)?;
                if !core.paused()
                    || p.login != login
                    || p.id != self.playback_id
                    || p.selection.id != *id
                    || p.privacy != privacy
                    || p.until < Instant::now()
                {
                    return Err(STALE);
                }
                let bytes = checked(core.store.audio(&p.selection))?;
                return Ok((
                    [
                        ("content-type", "audio/wav"),
                        ("x-privacy", &privacy.to_string()),
                    ],
                    bytes,
                )
                    .into_response());
            }
            (Method::DELETE, ["playback", id]) => {
                if !core
                    .playback
                    .as_ref()
                    .is_some_and(|p| p.login == login && p.id == *id)
                {
                    return Err(STALE);
                }
                core.playback = None;
                json!({})
            }
            _ => return Err(Error(StatusCode::NOT_FOUND, "unknown_route")),
        };
        Ok(Json(value).into_response())
    }
}

fn events(updates: watch::Receiver<Notice>, end: watch::Receiver<bool>) -> Response {
    let feed = futures_util::stream::unfold(
        (updates, end, true),
        |(mut rx, mut closed, first)| async move {
            if !first {
                tokio::select! {
                    biased;
                    _=closed.changed()=>return None,
                    changed=rx.changed()=>changed.ok()?,
                }
            }
            if *closed.borrow() {
                return None;
            }
            let event = *rx.borrow_and_update();
            let kind = if event.purge && !first {
                "purge"
            } else {
                "refresh"
            };
            let data = json!({"type":kind,"privacy":event.privacy}).to_string();
            Some((
                Ok::<_, Infallible>(Event::default().data(data)),
                (rx, closed, false),
            ))
        },
    );
    Sse::new(feed)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(10)))
        .into_response()
}
