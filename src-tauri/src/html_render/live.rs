use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

use base64::{engine::general_purpose::STANDARD, Engine};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, oneshot, Semaphore},
    time::{timeout, Instant},
};

use super::browser::{self, Capture, Cdp, PreviewStep};
use crate::app_mcp::{KivioServer, ToolOutput};

pub(crate) const NAME: &str = "kivio_preview";
const DOCK_EVENT: &str = "dock-preview-changed";
const IDLE: Duration = Duration::from_secs(120);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
static LIVE_SLOTS: Semaphore = Semaphore::const_new(2);

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Open {
        html: String,
        #[serde(default = "show_by_default")]
        show: bool,
    },
    OpenUrl {
        url: String,
        #[serde(default = "show_by_default")]
        show: bool,
    },
    NavigateUrl {
        id: String,
        url: String,
    },
    List,
    Status {
        id: String,
    },
    Close {
        id: String,
    },
    Navigate {
        id: String,
        html: String,
    },
    Resize {
        id: String,
        width: u32,
        height: u32,
    },
    SetAppearance {
        id: String,
        dark: bool,
    },
    Dialog {
        id: String,
        accept: bool,
        #[serde(default)]
        text: String,
    },
    Snapshot {
        id: String,
    },
    Interact {
        id: String,
        steps: Vec<PreviewStep>,
    },
    RecordingStart {
        id: String,
    },
    RecordingStop {
        id: String,
    },
}

fn show_by_default() -> bool {
    true
}
pub(super) struct LiveSession {
    requests: mpsc::Receiver<Request>,
    pub(super) visible: bool,
    notifications: Option<PageNotifications>,
}

pub(crate) fn definition() -> Value {
    let mut schema = json!(schemars::schema_for!(Action));
    schema["type"] = json!("object");
    json!({"name":NAME,"description":"Control isolated live HTML previews in this CLI session. By default, open a browser window and show its screen in the conversation's Preview dock. Use show=false for a background-only preview. Open or navigate with self-contained HTML, or use open_url/navigate_url for a user-approved loopback development server. Snapshot returns an accessibility tree. Use its aria-ref values or CSS selectors to interact. Take a new snapshot after navigation. Actions include click, fill, press, hover, select, scroll, drag, upload, read_text, wait_for and evaluate. Dialog sets how the next dialog is answered. Record up to 16 seconds of sampled viewport frames and save an animated GIF. Previews expire after two idle minutes.","inputSchema":schema})
}

#[derive(Default, Clone)]
pub(crate) struct PreviewBook(Arc<Mutex<BookState>>);
#[derive(Default)]
struct BookState {
    closed: bool,
    pages: BTreeMap<String, LivePage>,
}

struct LivePage {
    sender: mpsc::Sender<Request>,
    dock: Option<(Instant, DockConversation)>,
}

#[derive(Clone)]
struct DockConversation {
    app: AppHandle,
    id: String,
}

struct PageNotifications {
    book: std::sync::Weak<Mutex<BookState>>,
    id: String,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum DockChange {
    Opened,
    Updated,
    Closed,
}

impl DockConversation {
    fn notify(&self, id: &str, kind: DockChange) {
        let _ = self.app.emit(
            DOCK_EVENT,
            json!({"conversationId":self.id,"id":id,"kind":kind}),
        );
    }
}

impl PageNotifications {
    fn updated(&self) {
        if let Some(book) = self.book.upgrade() {
            if let Some((_, dock)) = book
                .lock()
                .pages
                .get(&self.id)
                .and_then(|page| page.dock.as_ref())
            {
                dock.notify(&self.id, DockChange::Updated);
            }
        }
    }
}

impl BookState {
    fn remove(&mut self, id: &str) -> bool {
        let Some(page) = self.pages.remove(id) else {
            return false;
        };
        page.notify(id, DockChange::Closed);
        true
    }
}

impl LivePage {
    fn notify(&self, id: &str, kind: DockChange) {
        if let Some((_, dock)) = &self.dock {
            dock.notify(id, kind);
        }
    }
}

struct Request {
    action: RequestAction,
    done: oneshot::Sender<Result<Reply, String>>,
}

async fn dock_frame<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    cdp: &mut Cdp<R, W>,
) -> Result<DockFrame, String> {
    let info = cdp.call("Target.getTargetInfo", json!({}), true).await?;
    let url = info["targetInfo"]["url"].as_str().unwrap_or_default();
    let mut capture = cdp
        .call(
            "Page.captureScreenshot",
            json!({"format":"png","captureBeyondViewport":false}),
            true,
        )
        .await?;
    let Value::String(image_png_base64) = capture["data"].take() else {
        return Err("Browser returned an empty screenshot".into());
    };
    Ok(DockFrame {
        title: info["targetInfo"]["title"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(super::MAX_TITLE)
            .collect(),
        url: if url == browser::PAGE_URL {
            String::new()
        } else {
            url.chars().take(2048).collect()
        },
        image_png_base64,
    })
}

enum RequestAction {
    Tool(Action),
    Frame,
    Focus,
}

enum Reply {
    Snapshot(Capture),
    Info(Value),
    Recording(Vec<u8>),
    Frame(DockFrame),
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum DockAction {
    List,
    Frame { id: String },
    Focus { id: String },
    Close { id: String },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum DockReply {
    Sessions { ids: Vec<String> },
    Frame { frame: DockFrame },
    Done,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DockFrame {
    title: String,
    url: String,
    image_png_base64: String,
}

#[tauri::command]
pub(crate) async fn dock_preview_control(
    app: AppHandle,
    window: WebviewWindow,
    conversation_id: String,
    action: DockAction,
) -> Result<DockReply, String> {
    if window.label() != "chat"
        && crate::chat::popout::conversation_id_from_label(window.label())
            != Some(conversation_id.as_str())
    {
        return Err("This window cannot access this conversation's previews".into());
    }
    let books = app.state::<KivioServer>().preview_books(&conversation_id);
    let (id, request) = match action {
        DockAction::List => {
            let mut sessions: Vec<_> = books.iter().flat_map(PreviewBook::dock_pages).collect();
            sessions.sort_unstable_by(|a, b| b.0.cmp(&a.0));
            return Ok(DockReply::Sessions {
                ids: sessions.into_iter().map(|(_, id)| id).collect(),
            });
        }
        DockAction::Frame { id } => (id, Some(RequestAction::Frame)),
        DockAction::Focus { id } => (id, Some(RequestAction::Focus)),
        DockAction::Close { id } => (id, None),
    };
    let book = books
        .iter()
        .find(|book| book.has_dock_page(&id))
        .ok_or("This preview has closed")?;
    match request {
        Some(request) => match book.send(&id, request).await? {
            Reply::Frame(frame) => Ok(DockReply::Frame { frame }),
            _ => Ok(DockReply::Done),
        },
        None => {
            book.0.lock().remove(&id);
            Ok(DockReply::Done)
        }
    }
}

fn development_url(value: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(value).map_err(|_| "Invalid development URL")?;
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(host)) => host == "localhost",
        None => false,
    };
    if !local
        || !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Expected a loopback HTTP development URL without embedded credentials".into());
    }
    Ok(url)
}

impl PreviewBook {
    pub(crate) fn revoke(&self) {
        let mut book = self.0.lock();
        book.closed = true;
        for (id, page) in std::mem::take(&mut book.pages) {
            page.notify(&id, DockChange::Closed);
        }
    }

    fn dock_pages(&self) -> Vec<(Instant, String)> {
        self.0
            .lock()
            .pages
            .iter()
            .filter_map(|(id, page)| {
                let (opened, _) = page.dock.as_ref()?;
                (!page.sender.is_closed()).then(|| (*opened, id.clone()))
            })
            .collect()
    }

    fn has_dock_page(&self, id: &str) -> bool {
        self.0
            .lock()
            .pages
            .get(id)
            .is_some_and(|page| page.dock.is_some())
    }

    pub(crate) async fn call(
        &self,
        app: &AppHandle,
        source: &str,
        grant: Option<&str>,
        args: &Value,
    ) -> Result<ToolOutput, String> {
        let mut action: Action = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
        let mut missing_images = Vec::new();
        if let Action::Open { html, .. } | Action::Navigate { html, .. } = &mut action {
            let (prepared, missing) =
                super::prepare_preview_page(app, source, super::HtmlSource::Inline(html)).await?;
            *html = prepared;
            missing_images = missing;
        }
        if let Action::OpenUrl { url, .. } | Action::NavigateUrl { url, .. } = &action {
            let url = development_url(url)?;
            crate::chat::orchestration::workspace_source(app, source, grant, true)?;
            crate::chat::orchestration::approve_once(app,source,NAME,&json!({"development_origin":url.origin().ascii_serialization(),"access":"Open and interact with this local development server"})).await?;
            crate::chat::orchestration::workspace_source(app, source, grant, true)?;
        }
        if matches!(
            action,
            Action::RecordingStart { .. } | Action::RecordingStop { .. }
        ) {
            crate::chat::orchestration::workspace_source(app, source, grant, true)?;
        }
        let opening = match &action {
            Action::Open { show, .. } | Action::OpenUrl { show, .. } => Some(*show),
            _ => None,
        };
        let (id, action) = match action {
            Action::List => {
                let book = self.0.lock();
                let ids: Vec<_> = book
                    .pages
                    .iter()
                    .filter_map(|(id, page)| (!page.sender.is_closed()).then_some(id))
                    .collect();
                return Ok(json!({"ids":ids}).into());
            }
            Action::Close { id } => return Ok(json!({"closed":self.0.lock().remove(&id)}).into()),
            Action::OpenUrl { url, show } => {
                let exe = browser::executable(app).await?;
                let id = self
                    .open(&exe, "<!doctype html><title>Preview</title>".into(), show)
                    .await?;
                (id.clone(), Action::NavigateUrl { id, url })
            }
            Action::Open { html, show } => {
                let exe = browser::executable(app).await?;
                let id = self.open(&exe, html, show).await?;
                (id.clone(), Action::Snapshot { id })
            }
            Action::Resize { width, height, .. }
                if !(super::MIN_PREVIEW_WIDTH..=super::MAX_PREVIEW_WIDTH).contains(&width)
                    || !(80..=2000).contains(&height) =>
            {
                return Err("Viewport must be 240–1600 by 80–2000 pixels".into())
            }
            Action::Interact { ref steps, .. } if steps.len() > 16 => {
                return Err("At most 16 actions per preview call".into())
            }
            action => {
                let id = match &action {
                    Action::Status { id }
                    | Action::NavigateUrl { id, .. }
                    | Action::Navigate { id, .. }
                    | Action::Resize { id, .. }
                    | Action::SetAppearance { id, .. }
                    | Action::Dialog { id, .. }
                    | Action::Snapshot { id }
                    | Action::Interact { id, .. }
                    | Action::RecordingStart { id }
                    | Action::RecordingStop { id } => id,
                    _ => unreachable!(),
                }
                .clone();
                (id, action)
            }
        };
        let reply = self.request(&id, action).await;
        if let Some(visible) = opening {
            let mut book = self.0.lock();
            if reply.is_err() {
                book.remove(&id);
            } else if visible {
                let page = book.pages.get_mut(&id).ok_or("This preview has closed")?;
                page.dock = Some((
                    Instant::now(),
                    DockConversation {
                        app: app.clone(),
                        id: source.into(),
                    },
                ));
                page.notify(&id, DockChange::Opened);
            }
        }
        match reply? {
            Reply::Snapshot(s) => {
                let mut metadata = json!({"id":id,"observations":s.observations,"console":s.console,"content_height":s.content_height,"captured_height":s.captured_height,"missing_images":missing_images});
                if let Some(tree) = s.accessibility_tree {
                    metadata["accessibility_tree"] = tree;
                }
                Ok(ToolOutput {
                    text: metadata.to_string(),
                    structured: Some(metadata),
                    image_png_base64: Some(s.png_base64),
                    pending_image: None,
                })
            }
            Reply::Info(value) => Ok(value.into()),
            Reply::Recording(bytes) => {
                if self.0.lock().closed {
                    return Err("Preview session was revoked".into());
                }
                crate::chat::orchestration::workspace_source(app, source, grant, true)?;
                let path = crate::chat::storage::conversation_attachments_dir(app, source)?
                    .join(format!("preview-{}.gif", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
                std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
                Ok(json!({"path":path,"mime_type":"image/gif"}).into())
            }
            Reply::Frame(_) => unreachable!("Tool requests do not return dock frames"),
        }
    }

    async fn open(&self, exe: &Path, html: String, visible: bool) -> Result<String, String> {
        let permit = LIVE_SLOTS
            .try_acquire()
            .map_err(|_| "Close another live preview before opening one")?;
        let (tx, rx) = mpsc::channel(4);
        let id = uuid::Uuid::new_v4().to_string();
        {
            let mut book = self.0.lock();
            if book.closed {
                return Err("Preview session was revoked".into());
            }
            book.pages.insert(
                id.clone(),
                LivePage {
                    sender: tx,
                    dock: None,
                },
            );
        }
        let exe = exe.to_owned();
        let owner = Arc::downgrade(&self.0);
        let key = id.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = browser::run_capture(
                &exe,
                &html,
                super::COLUMN_WIDTH,
                true,
                &[],
                Instant::now() + Duration::from_secs(900),
                Some(LiveSession {
                    requests: rx,
                    visible,
                    notifications: visible.then(|| PageNotifications {
                        book: owner.clone(),
                        id: key.clone(),
                    }),
                }),
            )
            .await;
            if let Some(book) = owner.upgrade() {
                book.lock().remove(&key);
            }
        });
        Ok(id)
    }

    async fn request(&self, id: &str, action: Action) -> Result<Reply, String> {
        self.send(id, RequestAction::Tool(action)).await
    }

    async fn send(&self, id: &str, action: RequestAction) -> Result<Reply, String> {
        let (done, rx) = oneshot::channel();
        self.0
            .lock()
            .pages
            .get(id)
            .ok_or("Unknown or expired preview in this session")?
            .sender
            .try_send(Request { action, done })
            .map_err(|_| "Preview is closed or busy")?;
        timeout(COMMAND_TIMEOUT + Duration::from_secs(2), rx)
            .await
            .map_err(|_| "Preview call timed out")?
            .map_err(|_| "Preview browser exited")?
    }
}

const PERIOD: Duration = Duration::from_millis(400);
struct Recording {
    frames: Vec<Vec<u8>>,
    next: Instant,
}
impl Recording {
    async fn sample<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
        &mut self,
        cdp: &mut Cdp<R, W>,
    ) -> Result<(), String> {
        let response = cdp
            .call(
                "Page.captureScreenshot",
                json!({"format":"jpeg","quality":55,"captureBeyondViewport":false}),
                true,
            )
            .await?;
        let data = STANDARD
            .decode(response["data"].as_str().ok_or("Empty browser frame")?)
            .map_err(|e| e.to_string())?;
        if data.len() > 1024 * 1024 {
            return Err("Browser frame exceeds 1 MiB".into());
        }
        self.frames.push(data);
        self.next = Instant::now() + PERIOD;
        Ok(())
    }
    fn encode(self) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::gif::GifEncoder::new_with_speed(&mut bytes, 15);
        encoder
            .set_repeat(image::codecs::gif::Repeat::Infinite)
            .map_err(|e| e.to_string())?;
        for data in self.frames {
            let image = image::load_from_memory_with_format(&data, image::ImageFormat::Jpeg)
                .map_err(|e| e.to_string())?;
            let picture = image.thumbnail(480, 320).into_rgba8();
            let mut canvas = image::RgbaImage::from_pixel(480, 320, image::Rgba([0, 0, 0, 255]));
            image::imageops::overlay(
                &mut canvas,
                &picture,
                i64::from(480 - picture.width()) / 2,
                i64::from(320 - picture.height()) / 2,
            );
            let frame =
                image::Frame::from_parts(canvas, 0, 0, image::Delay::from_numer_denom_ms(400, 1));
            encoder.encode_frame(frame).map_err(|e| e.to_string())?;
        }
        drop(encoder);
        Ok(bytes)
    }
}

pub(super) async fn serve<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    cdp: &mut Cdp<R, W>,
    LiveSession {
        mut requests,
        notifications,
        ..
    }: LiveSession,
    mut width: u32,
    mut dark: bool,
) -> Result<(), String> {
    let mut height = 600;
    cdp.call(
        "Emulation.setDeviceMetricsOverride",
        json!({"width":width,"height":height,"deviceScaleFactor":1,"mobile":false}),
        true,
    )
    .await?;
    let mut recording: Option<Recording> = None;
    let mut last = Instant::now();
    loop {
        if requests.is_closed() || !cdp.has_page() {
            return Ok(());
        }
        let next = recording
            .as_ref()
            .filter(|r| r.frames.len() < 40)
            .map(|r| r.next);
        let request = tokio::select! {
            biased;
            _=tokio::time::sleep_until(last+IDLE)=>return Ok(()),
            _=tokio::time::sleep_until(next.unwrap_or(last+IDLE)),if next.is_some()=>{
                timeout(COMMAND_TIMEOUT,recording.as_mut().unwrap().sample(cdp)).await.map_err(|_|"Browser recording timed out")??;
                continue;
            },
            value=requests.recv()=>match value{Some(value)=>value,None=>return Ok(())},
            event=cdp.read_message()=>{
                let event = event?;
                timeout(COMMAND_TIMEOUT,cdp.handle_message(&event)).await.map_err(|_|"Browser event timed out")??;
                if let Some(notify) = &notifications {
                    if matches!(event["method"].as_str(), Some("Page.loadEventFired" | "Page.navigatedWithinDocument")) {
                        notify.updated();
                    }
                }
                continue;
            },
        };
        if request.done.is_closed() || requests.is_closed() {
            continue;
        }
        if !matches!(&request.action, RequestAction::Frame) {
            last = Instant::now();
        }
        let changed = matches!(
            &request.action,
            RequestAction::Tool(
                Action::Interact { .. }
                    | Action::Navigate { .. }
                    | Action::NavigateUrl { .. }
                    | Action::Resize { .. }
                    | Action::SetAppearance { .. }
            )
        );
        let result=timeout(COMMAND_TIMEOUT,async {
            match request.action {
                RequestAction::Frame => dock_frame(cdp).await.map(Reply::Frame),
                RequestAction::Focus => {
                    cdp.call("Page.bringToFront", json!({}), true).await?;
                    Ok(Reply::Info(Value::Null))
                }
                RequestAction::Tool(action) => match action {
                Action::Status{..}=>{
                    let info=cdp.call("Runtime.evaluate",json!({"expression":"({url:location.href,title:document.title,loading:document.readyState!=='complete',text:(document.body?.innerText??'').slice(0,12000)})","returnByValue":true}),true).await?;
                    Ok(Reply::Info(json!({"width":width,"height":height,"dark":dark,"recording":recording.is_some(),"page":info["result"]["value"]})))
                }
                Action::Snapshot{..}=>{
                    let mut capture = browser::capture_page(cdp,width,&[]).await?;
                    capture.accessibility_tree = Some(cdp.accessibility_snapshot().await?);
                    Ok(Reply::Snapshot(capture))
                },
                Action::Interact{steps,..}=>browser::capture_page(cdp,width,&steps).await.map(Reply::Snapshot),
                Action::Navigate{html,..}=>{
                    cdp.navigate_html(&html).await?;
                    browser::capture_page(cdp,width,&[]).await.map(Reply::Snapshot)
                }
                Action::NavigateUrl{url,..}=>{
                    cdp.navigate_development_url(&development_url(&url)?).await?;
                    browser::capture_page(cdp,width,&[]).await.map(Reply::Snapshot)
                }
                Action::Resize{width:w,height:h,..}=>{
                    cdp.call("Emulation.setDeviceMetricsOverride",json!({"width":w,"height":h,"deviceScaleFactor":1,"mobile":false}),true).await?;
                    width=w;height=h;
                    Ok(Reply::Info(json!({"width":width,"height":height})))
                }
                Action::SetAppearance{dark:value,..}=>{
                    cdp.set_color_scheme(value).await?;
                    dark=value;
                    Ok(Reply::Info(json!({"dark":dark})))
                }
                Action::Dialog{accept,text,..}=>{
                    cdp.set_dialog(accept,text);Ok(Reply::Info(json!({"armed":true})))
                }
                Action::RecordingStart{..}=>{
                    if recording.is_some(){return Err("Already recording".into());}
                    let mut new=Recording{frames:Vec::new(),next:Instant::now()};
                    new.sample(cdp).await?;recording=Some(new);
                    Ok(Reply::Info(json!({"recording":true})))
                }
                Action::RecordingStop{..}=>{
                    let frames=recording.take().ok_or("No active recording")?;
                    tokio::task::spawn_blocking(move ||frames.encode()).await.map_err(|e|e.to_string())?.map(Reply::Recording)
                }
                    _=>Err("Unsupported live preview action".into()),
                },
            }
        }).await;
        match result {
            Ok(value) => {
                let _ = request.done.send(value);
                if changed {
                    if let Some(notify) = &notifications {
                        notify.updated();
                    }
                }
            }
            Err(_) => {
                let _ = request
                    .done
                    .send(Err("Preview command timed out; session closed".into()));
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires a local Chromium browser"]
    async fn live_preview_retains_state_across_calls_and_records_real_frames() {
        let exe = browser::system_browser().expect("local browser");
        let book = PreviewBook::default();
        let id = book
            .open(
                &exe,
                "<title>Live edit</title><button onclick='this.textContent=prompt(\"value\")'>Edit</button>".into(),
                false,
            )
            .await
            .unwrap();
        let req = |action| book.request(&id, action);
        let Reply::Snapshot(first) = req(Action::Snapshot { id: id.clone() }).await.unwrap() else {
            panic!("expected accessibility snapshot")
        };
        assert!(book.dock_pages().is_empty());
        let Reply::Frame(initial_frame) = book.send(&id, RequestAction::Frame).await.unwrap()
        else {
            panic!("expected a dock frame")
        };
        assert_eq!(initial_frame.title, "Live edit");
        assert!(initial_frame.url.is_empty());
        let frame_pixels = |frame: &DockFrame| {
            let bytes = STANDARD.decode(&frame.image_png_base64).unwrap();
            image::load_from_memory(&bytes).unwrap().into_rgba8()
        };
        let pixels = frame_pixels(&initial_frame);
        assert_eq!(pixels.height(), 600);
        let [red, green, blue, alpha] = pixels.get_pixel(300, 100).0;
        assert_eq!(alpha, 255, "the dark canvas must fill the dock frame");
        assert!(red < 64 && green < 64 && blue < 64);
        let tree = first.accessibility_tree.unwrap();
        let button = tree["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["role"] == "button" && node["name"] == "Edit")
            .unwrap()["ref"]
            .as_str()
            .unwrap()
            .to_owned();
        req(Action::Dialog {
            id: id.clone(),
            accept: true,
            text: "saved".into(),
        })
        .await
        .unwrap();
        req(Action::Interact {
            id: id.clone(),
            steps: vec![PreviewStep::Click {
                selector: button.clone(),
            }],
        })
        .await
        .unwrap();
        let Reply::Snapshot(s) = req(Action::Interact {
            id: id.clone(),
            steps: vec![PreviewStep::ReadText {
                selector: "button".into(),
            }],
        })
        .await
        .unwrap() else {
            panic!("snapshot")
        };
        assert_eq!(s.observations, ["saved"]);
        let Reply::Frame(edited_frame) = book.send(&id, RequestAction::Frame).await.unwrap() else {
            panic!("expected a dock frame after editing")
        };
        assert_ne!(
            initial_frame.image_png_base64,
            edited_frame.image_png_base64
        );
        req(Action::Snapshot { id: id.clone() }).await.unwrap();
        assert!(req(Action::Interact {
            id: id.clone(),
            steps: vec![PreviewStep::ReadText { selector: button }]
        })
        .await
        .is_err());
        req(Action::SetAppearance {
            id: id.clone(),
            dark: false,
        })
        .await
        .unwrap();
        let Reply::Frame(light_frame) = book.send(&id, RequestAction::Frame).await.unwrap() else {
            panic!("expected a light dock frame");
        };
        assert_eq!(frame_pixels(&light_frame).get_pixel(300, 100).0, [255; 4]);
        req(Action::RecordingStart { id: id.clone() })
            .await
            .unwrap();
        req(Action::Navigate {
            id: id.clone(),
            html: "<p>Next</p>".into(),
        })
        .await
        .unwrap();
        tokio::time::sleep(PERIOD * 2).await;
        let Reply::Recording(bytes) = req(Action::RecordingStop { id: id.clone() }).await.unwrap()
        else {
            panic!("recording")
        };
        use image::AnimationDecoder;
        let frames = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert!(frames.len() >= 2);
        assert!(PreviewBook::default()
            .request(&id, Action::Status { id: id.clone() })
            .await
            .is_err());
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/app", server.local_addr().unwrap());
        let page = axum::Router::new().route(
            "/app",
            axum::routing::get(|| async {
                axum::response::Html(r#"<title>Local development</title><main>hello</main><iframe src="/frame"></iframe>"#)
            }),
        ).route("/frame", axum::routing::get(|| async {
            axum::response::Html(r#"<button onclick="this.textContent='done'">Frame action</button>"#)
        }));
        let listener = tokio::spawn(async move { axum::serve(server, page).await.unwrap() });
        req(Action::NavigateUrl {
            id: id.clone(),
            url: url.clone(),
        })
        .await
        .unwrap();
        let Reply::Snapshot(local) = req(Action::Interact {
            id: id.clone(),
            steps: vec![PreviewStep::ReadText {
                selector: "main".into(),
            }],
        })
        .await
        .unwrap() else {
            panic!("snapshot")
        };
        assert_eq!(local.observations, ["hello"]);
        let Reply::Frame(development_frame) = book.send(&id, RequestAction::Frame).await.unwrap()
        else {
            panic!("expected a development server frame")
        };
        assert_eq!(development_frame.title, "Local development");
        assert_eq!(development_frame.url, url);
        assert_eq!(
            frame_pixels(&development_frame).get_pixel(600, 100).0,
            [255; 4],
            "the selected appearance must survive navigation"
        );
        let Reply::Snapshot(framed) = req(Action::Snapshot { id: id.clone() }).await.unwrap()
        else {
            panic!("missing frame snapshot")
        };
        let tree = framed.accessibility_tree.unwrap();
        let target = tree["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == "Frame action" && n["role"] == "button")
            .unwrap()["ref"]
            .as_str()
            .unwrap();
        let Reply::Snapshot(clicked) = req(Action::Interact {
            id: id.clone(),
            steps: vec![
                PreviewStep::Click {
                    selector: target.into(),
                },
                PreviewStep::ReadText {
                    selector: target.into(),
                },
            ],
        })
        .await
        .unwrap() else {
            panic!("missing click result")
        };
        assert_eq!(clicked.observations, ["clicked", "done"]);
        listener.abort();
        book.revoke();
        assert!(req(Action::Status { id: id.clone() }).await.is_err());
    }
}
