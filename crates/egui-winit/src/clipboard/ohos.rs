//! Ordered, asynchronous access to the system pasteboard.
//!
//! Every pasteboard IPC (including `OH_Pasteboard_GetChangeCount`, i.e. [`ClipboardClient::revision`])
//! runs on the winit OHOS bridge executor via [`CommandQueue`], never on the `ArkTS` UI thread.
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use egui::mutex::Mutex;
use std::sync::{Arc, mpsc};

use winit::platform::ohos::{
    ability::OpenHarmonyApp, plugins::clipboard::ClipboardClient,
    plugins::permission::PermissionExt as _, task::CommandQueue,
};

pub(super) struct Clipboard {
    app: OpenHarmonyApp,
    commands: CommandQueue,
    cache: Arc<Mutex<Option<(u32, String)>>>,

    /// The last pasteboard revision observed off the UI thread, see [`RevisionCell`].
    revision: Arc<RevisionCell>,

    /// Coalesces revision refreshes requested by [`Self::get`].
    revision_refresh_pending: Arc<AtomicBool>,
    paste_tx: mpsc::Sender<(Option<egui::Id>, String)>,
    paste_rx: mpsc::Receiver<(Option<egui::Id>, String)>,
}

impl Clipboard {
    pub fn new(app: OpenHarmonyApp) -> Self {
        let (paste_tx, paste_rx) = mpsc::channel();
        Self {
            app,
            commands: CommandQueue::default(),
            cache: Arc::default(),
            revision: Arc::default(),
            revision_refresh_pending: Arc::default(),
            paste_tx,
            paste_rx,
        }
    }

    /// Queries the live pasteboard revision. Blocking IPC: only call this on the bridge executor.
    fn revision(app: &OpenHarmonyApp) -> Option<u32> {
        ClipboardClient::new(app).ok()?.revision().ok()
    }

    /// Returns the cached text if it matches the last revision observed off the UI thread.
    ///
    /// Never performs pasteboard IPC on the calling (UI) thread: the revision is refreshed
    /// asynchronously, so a change made by another app is picked up by a later call.
    pub fn get(&self) -> Option<String> {
        let revision = self.revision.load();
        let value = self
            .cache
            .lock()
            .as_ref()
            .and_then(|(stored, text)| (Some(*stored) == revision).then(|| text.clone()));
        if value.is_none() {
            self.read(None);
        } else {
            self.refresh_revision();
        }
        value
    }

    /// Refreshes [`Self::revision`] on the bridge executor, coalescing concurrent requests.
    fn refresh_revision(&self) {
        if self.revision_refresh_pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let app = self.app.clone();
        let revision = Arc::clone(&self.revision);
        let pending = Arc::clone(&self.revision_refresh_pending);
        self.commands.push(async move {
            pending.store(false, Ordering::Release);
            revision.store(Self::revision(&app));
        });
    }

    pub fn request_paste(&self, ctx: &egui::Context) {
        self.read(Some(ctx.clone()));
    }

    fn read(&self, ctx: Option<egui::Context>) {
        let app = self.app.clone();
        let cache = Arc::clone(&self.cache);
        let revision_cell = Arc::clone(&self.revision);
        let tx = self.paste_tx.clone();
        let target = ctx.as_ref().and_then(|ctx| ctx.memory(|m| m.focused()));
        self.commands.push(async move {
            let revision = Self::revision(&app);
            let result: Result<_, winit::platform::ohos::ability::napi_ohos::Error> = async {
                if ctx.is_some() {
                    let _ = app
                        .request_permission("ohos.permission.READ_PASTEBOARD")
                        .await?;
                }
                Ok(ClipboardClient::new(&app)?.read_text().await?)
            }
            .await;
            match result {
                Ok(text) => {
                    let latest = Self::revision(&app);
                    revision_cell.store(latest);
                    *cache.lock() = revision
                        .filter(|revision| Some(*revision) == latest)
                        .zip(text.clone());
                    if let (Some(ctx), Some(text)) = (ctx, text) {
                        let _ = tx.send((target, text));
                        ctx.request_repaint();
                    }
                }
                Err(error) => log::warn!("OHOS pasteboard read failed: {error}"),
            }
        });
    }

    pub fn drain_pastes(&self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let focused = ctx.memory(|m| m.focused());
        for (target, text) in self.paste_rx.try_iter() {
            // A permission dialog/read can outlive the editor that requested it.
            if target == focused && !text.is_empty() {
                input
                    .events
                    .push(egui::Event::Paste(text.replace("\r\n", "\n")));
            }
        }
    }

    pub fn set_text(&self, text: String) {
        let app = self.app.clone();
        let cache = Arc::clone(&self.cache);
        let revision_cell = Arc::clone(&self.revision);
        self.commands.push(async move {
            let result = async { ClipboardClient::new(&app)?.write_text(text.clone()).await }.await;
            match result {
                Ok(()) => {
                    let latest = Self::revision(&app);
                    revision_cell.store(latest);
                    *cache.lock() = latest.map(|revision| (revision, text));
                }
                Err(error) => log::warn!("OHOS pasteboard write failed: {error}"),
            }
        });
    }

    pub fn set_image(&self, image: &egui::ColorImage) {
        let app = self.app.clone();
        let width = image.width() as u32;
        let height = image.height() as u32;
        let rgba: Vec<u8> = image
            .pixels
            .iter()
            .flat_map(|pixel| pixel.to_srgba_unmultiplied())
            .collect();
        self.commands.push(async move {
            let result = async {
                ClipboardClient::new(&app)?
                    .write_image(&rgba, width, height)
                    .await
            }
            .await;
            if let Err(error) = result {
                log::warn!("OHOS image clipboard write failed: {error}");
            }
        });
    }
}

/// A lock-free `Option<u32>` pasteboard revision, readable from the UI thread without IPC.
#[derive(Debug)]
struct RevisionCell(AtomicU64);

impl RevisionCell {
    const NONE: u64 = u64::MAX;

    fn load(&self) -> Option<u32> {
        match self.0.load(Ordering::Acquire) {
            Self::NONE => None,
            revision => u32::try_from(revision).ok(),
        }
    }

    fn store(&self, revision: Option<u32>) {
        self.0
            .store(revision.map_or(Self::NONE, u64::from), Ordering::Release);
    }
}

impl Default for RevisionCell {
    fn default() -> Self {
        Self(AtomicU64::new(Self::NONE))
    }
}
