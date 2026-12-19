use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Theme, Window, WindowId};

use crate::alloc;
use crate::bedrock_scene::{self, BedrockResourcePack};
use crate::render::GpuContext;
use crate::resources::{self, MinecraftReleaseCatalog, ResourcePack};
use crate::scene::{BuiltScene, FACE_WARNING_THRESHOLD, SceneBuilder};
use crate::schematic::{self, Edition, Schematic};
use crate::ui_text;
use crate::updates::{self, SemanticVersion, UpdateCheckResult, UpdateInfo};

const KNOWN_SAMPLE_VERSION: &str = "1.20.4";

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragMode {
    None,
    Orbit,
    Pan,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BannerSeverity {
    Info,
    Success,
    Warning,
    Error,
}

struct UpdateBanner {
    severity: BannerSeverity,
    title: String,
    message: String,
    action_label: Option<String>,
    action_enabled: bool,
}

struct PendingVersionDialog {
    file_name: String,
    schematic: Schematic,
    read_ms: f64,
    read_alloc_bytes: u64,
    catalog: Option<MinecraftReleaseCatalog>,
    catalog_problem: Option<String>,
    release_ids: Vec<String>,
    version_text: String,
    validation_error: bool,
}

struct PendingUpdateConfirm {
    update: UpdateInfo,
}

struct LoadedSceneResult {
    file_name: String,
    schematic: Schematic,
    read_ms: f64,
    built: BuiltScene,
    version_id: String,
    used_manual_pack: bool,
    auto_pack_path: Option<PathBuf>,
    was_cached: Option<bool>,
    selection_note: String,
    allocated_mb: f64,
}

enum WorkerEvent {
    Status(String),
    ResourcePackSelected(Result<(PathBuf, String), String>),
    SchematicRead {
        file_name: String,
        result: Result<
            (
                Schematic,
                f64,
                u64,
                Result<MinecraftReleaseCatalog, String>,
            ),
            String,
        >,
    },
    SceneBuilt(Box<Result<LoadedSceneResult, String>>),
    UpdateChecked {
        manual: bool,
        result: UpdateCheckResult,
    },
    UpdateDownloadProgress(f64),
    UpdateDownloaded(Result<PathBuf, String>),
}

pub struct ShemBuildApp {
    initial_file: Option<PathBuf>,
    gpu: Option<GpuContext>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    tx: Sender<WorkerEvent>,
    rx: Receiver<WorkerEvent>,
    modifiers: ModifiersState,
    drag_mode: DragMode,
    last_cursor: (f32, f32),
    last_viewport_rect_px: [f32; 4],

    current_version: SemanticVersion,
    manual_pack_path: Option<PathBuf>,
    manual_pack_name: Option<String>,
    auto_pack_path: Option<PathBuf>,
    auto_pack_version: Option<String>,

    busy: bool,
    update_check_in_progress: bool,
    update_download_in_progress: bool,
    auto_update_started_at: Instant,
    auto_update_triggered: bool,
    available_update: Option<UpdateInfo>,
    update_banner: Option<UpdateBanner>,

    resource_pack_label: String,
    structure_info: String,
    material_count_label: String,
    materials: Vec<String>,
    render_notes: String,
    status_text: String,

    version_dialog: Option<PendingVersionDialog>,
    update_confirm_dialog: Option<PendingUpdateConfirm>,
}

impl ShemBuildApp {
    pub fn new(initial_file: Option<PathBuf>, initial_jar: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel();
        let egui_ctx = egui::Context::default();
        configure_fonts(&egui_ctx);

        let mut manual_pack_path = None;
        let mut manual_pack_name = None;
        let mut resource_pack_label = ui_text::get(
            "Ресурси завантажаться автоматично за потреби · кеш у LocalAppData",
            "Resources download when needed · cache in LocalAppData",
        )
        .to_owned();

        if let Some(jar) = initial_jar {
            let opened_name = ResourcePack::open(&jar)
                .map(|pack| pack.display_name)
                .or_else(|_| BedrockResourcePack::open(&jar).map(|pack| pack.display_name));
            if let Ok(display_name) = opened_name {
                resource_pack_label = format!(
                    "{}: {}",
                    ui_text::get("Ресурси", "Resources"),
                    display_name
                );
                manual_pack_name = Some(display_name);
                manual_pack_path = Some(jar);
            }
        }

        Self {
            initial_file,
            gpu: None,
            egui_ctx,
            egui_state: None,
            tx,
            rx,
            modifiers: ModifiersState::default(),
            drag_mode: DragMode::None,
            last_cursor: (0.0, 0.0),
            last_viewport_rect_px: [0.0, 0.0, 1280.0, 720.0],
            current_version: updates::current_version(),
            manual_pack_path,
            manual_pack_name,
            auto_pack_path: None,
            auto_pack_version: None,
            busy: false,
            update_check_in_progress: false,
            update_download_in_progress: false,
            auto_update_started_at: Instant::now(),
            auto_update_triggered: false,
            available_update: None,
            update_banner: None,
            resource_pack_label,
            structure_info: ui_text::get(
                "Відкрийте файл .schem або .mcstructure, щоб побачити його дані.",
                "Open a .schem or .mcstructure file to see its details.",
            )
            .to_owned(),
            material_count_label: ui_text::get("Матеріалів: 0", "Materials: 0").to_owned(),
            materials: Vec::new(),
            render_notes: String::new(),
            status_text: ui_text::get(
                "Відкрийте Sponge .schem або Bedrock .mcstructure. Для Java без вибраного архіву застосунок завантажить офіційний клієнтський JAR Mojang; для Bedrock виберіть ZIP-ресурсний пакет вручну.",
                "Open a Sponge .schem or Bedrock .mcstructure file. For Java, if no archive is selected, the app downloads the official Mojang client JAR; for Bedrock, choose a resource pack ZIP manually.",
            )
            .to_owned(),
            version_dialog: None,
            update_confirm_dialog: None,
        }
    }

    pub fn run(mut self) -> Result<()> {
        let event_loop = EventLoop::new().context("Cannot create the event loop.")?;
        event_loop.set_control_flow(ControlFlow::Poll);
        event_loop
            .run_app(&mut self)
            .context("The window event loop failed.")?;
        Ok(())
    }

    fn start_select_resource_pack(&mut self) {
        if self.busy {
            return;
        }
        self.busy = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .add_filter("Minecraft resources (.jar, .zip)", &["jar", "zip"])
                .pick_file();
            let Some(path) = picked else {
                let _ = tx.send(WorkerEvent::ResourcePackSelected(Err(String::new())));
                return;
            };
            let file_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("resource.jar")
                .to_owned();
            let _ = tx.send(WorkerEvent::Status(if ui_text::is_english() {
                format!("Reading resources from {file_name}…")
            } else {
                format!("Читаю ресурси з {file_name}…")
            }));
            let outcome = match ResourcePack::open(&path) {
                Ok(pack) => Ok((path, pack.display_name)),
                Err(java_error) => match BedrockResourcePack::open(&path) {
                    Ok(pack) => Ok((path, pack.display_name)),
                    Err(bedrock_error) => Err(if ui_text::is_english() {
                        format!(
                            "Could not read the selected resource archive as a Java client JAR or a Bedrock resource pack ZIP. Java error: {java_error}. Bedrock error: {bedrock_error}"
                        )
                    } else {
                        format!(
                            "Не вдалося використати ресурсний пакет як Java JAR або Bedrock ZIP. Помилка Java: {java_error}. Помилка Bedrock: {bedrock_error}"
                        )
                    }),
                },
            };
            let _ = tx.send(WorkerEvent::ResourcePackSelected(outcome));
        });
    }

    fn start_open_schematic_dialog(&mut self) {
        if self.busy {
            return;
        }
        self.busy = true;
        let has_manual_pack = self.manual_pack_path.is_some();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .add_filter(
                    "Minecraft schematics (.schem, .schematic, .nbt, .mcstructure)",
                    &["schem", "schematic", "nbt", "mcstructure"],
                )
                .pick_file();
            let Some(path) = picked else {
                let _ = tx.send(WorkerEvent::SchematicRead {
                    file_name: String::new(),
                    result: Err(String::new()),
                });
                return;
            };
            read_schematic_on_worker(path, has_manual_pack, tx);
        });
    }

    fn start_open_schematic_path(&mut self, path: PathBuf) {
        if self.busy {
            return;
        }
        self.busy = true;
        let has_manual_pack = self.manual_pack_path.is_some();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            read_schematic_on_worker(path, has_manual_pack, tx);
        });
    }

    fn start_build_scene(
        &mut self,
        file_name: String,
        schematic: Schematic,
        read_ms: f64,
        read_alloc_bytes: u64,
        version_id: String,
        selection_note: String,
    ) {
        self.busy = true;
        let manual_path = self.manual_pack_path.clone();
        let is_bedrock = schematic.edition == Edition::Bedrock;
        let auto_cached = if is_bedrock {
            None
        } else {
            self.auto_pack_version
                .as_deref()
                .filter(|v| *v == version_id)
                .and_then(|_| self.auto_pack_path.clone())
        };
        let tx = self.tx.clone();

        std::thread::spawn(move || {
            let outcome = (|| -> Result<LoadedSceneResult, String> {
                let build_alloc_before = alloc::allocated_bytes();

                if is_bedrock {
                    let Some(path) = manual_path else {
                        return Err(if ui_text::is_english() {
                            "No Bedrock resource pack is selected. Choose a Bedrock resource pack ZIP (with blocks.json and textures/terrain_texture.json) using the resource archive button, then open the .mcstructure again.".to_owned()
                        } else {
                            "Ресурсний пакет Bedrock не вибрано. Виберіть ZIP-архів ресурсного пакета Bedrock (із blocks.json і textures/terrain_texture.json) кнопкою вибору архіву ресурсів, а потім знову відкрийте .mcstructure.".to_owned()
                        });
                    };
                    let pack = BedrockResourcePack::open(&path)
                        .map_err(|e| format_resource_error(&e.to_string()))?;
                    let pack_name = pack.display_name.clone();
                    let _ = tx.send(WorkerEvent::Status(if ui_text::is_english() {
                        format!("Building textured Bedrock scene from {pack_name}…")
                    } else {
                        format!("Будую текстуровану Bedrock-сцену з {pack_name}…")
                    }));
                    let built = bedrock_scene::build(&schematic, pack)
                        .map_err(|e| format_scene_error(&e.to_string()))?;
                    let build_alloc_bytes = alloc::allocated_bytes() - build_alloc_before;
                    let allocated_mb = (read_alloc_bytes + build_alloc_bytes) as f64
                        / (1024.0 * 1024.0);
                    return Ok(LoadedSceneResult {
                        file_name,
                        schematic,
                        read_ms,
                        built,
                        version_id,
                        used_manual_pack: true,
                        auto_pack_path: None,
                        was_cached: None,
                        selection_note,
                        allocated_mb,
                    });
                }

                let mut used_manual_pack = false;
                let mut auto_pack_path = None;
                let mut was_cached = None;
                let mut final_version_id = version_id.clone();
                let mut final_selection_note = selection_note.clone();

                let pack = if let Some(path) = manual_path {
                    used_manual_pack = true;
                    ResourcePack::open(&path).map_err(|e| format_resource_error(&e.to_string()))?
                } else if let Some(path) = auto_cached {
                    auto_pack_path = Some(path.clone());
                    ResourcePack::open(&path).map_err(|e| format_resource_error(&e.to_string()))?
                } else {
                    let tx_progress = tx.clone();
                    let mut report = |msg: String| {
                        let _ = tx_progress.send(WorkerEvent::Status(msg));
                    };
                    let loaded = resources::open_for_version(
                        &version_id,
                        &selection_note,
                        Some(&mut report),
                    )
                    .map_err(|e| {
                        if ui_text::is_english() {
                            format!(
                                "Could not load resources for the selected Minecraft version ({e}). Choose an archive manually or retry with an internet connection."
                            )
                        } else {
                            format!(
                                "Не вдалося завантажити ресурси вибраної версії Minecraft: {e} Виберіть архів вручну або спробуйте знову з підключенням до інтернету."
                            )
                        }
                    })?;
                    auto_pack_path = Some(loaded.resource_pack.path.clone());
                    was_cached = Some(loaded.was_cached);
                    final_version_id = loaded.version_id;
                    final_selection_note = loaded.selection_note;
                    loaded.resource_pack
                };

                let _ = tx.send(WorkerEvent::Status(if ui_text::is_english() {
                    format!("Building textured scene from {}…", pack.display_name)
                } else {
                    format!("Будую текстуровану сцену з {}…", pack.display_name)
                }));

                let built = SceneBuilder::build(&schematic, pack)
                    .map_err(|e| format_scene_error(&e.to_string()))?;
                let build_alloc_bytes = alloc::allocated_bytes() - build_alloc_before;
                let allocated_mb = (read_alloc_bytes + build_alloc_bytes) as f64
                    / (1024.0 * 1024.0);

                Ok(LoadedSceneResult {
                    file_name,
                    schematic,
                    read_ms,
                    built,
                    version_id: final_version_id,
                    used_manual_pack,
                    auto_pack_path,
                    was_cached,
                    selection_note: final_selection_note,
                    allocated_mb,
                })
            })();
            let _ = tx.send(WorkerEvent::SceneBuilt(Box::new(outcome)));
        });
    }

    fn start_check_updates(&mut self, manual: bool) {
        if self.update_check_in_progress || self.update_download_in_progress {
            return;
        }
        self.update_check_in_progress = true;
        if manual {
            self.update_banner = Some(UpdateBanner {
                severity: BannerSeverity::Info,
                title: ui_text::get("Перевірка оновлень", "Checking for updates").to_owned(),
                message: ui_text::get(
                    "Звертаюся до GitHub Releases…",
                    "Contacting GitHub Releases…",
                )
                .to_owned(),
                action_label: None,
                action_enabled: false,
            });
        }
        let current = self.current_version.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = updates::check_for_updates(&current, true);
            let _ = tx.send(WorkerEvent::UpdateChecked { manual, result });
        });
    }

    fn start_download_update(&mut self, update: UpdateInfo) {
        if self.update_download_in_progress {
            return;
        }
        self.update_download_in_progress = true;
        self.update_banner = Some(UpdateBanner {
            severity: BannerSeverity::Info,
            title: ui_text::get("Завантаження оновлення", "Downloading update").to_owned(),
            message: if ui_text::is_english() {
                format!("Downloading the ShemBuild {} installer…", update.version)
            } else {
                format!("Завантажую інсталятор ShemBuild {}…", update.version)
            },
            action_label: None,
            action_enabled: false,
        });

        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let tx_progress = tx.clone();
            let mut report = |fraction: f64| {
                let _ = tx_progress.send(WorkerEvent::UpdateDownloadProgress(fraction));
            };
            let result = updates::download_update(&update, Some(&mut report))
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerEvent::UpdateDownloaded(result));
        });
    }

    fn process_worker_events(&mut self, event_loop: &ActiveEventLoop) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                WorkerEvent::Status(text) => {
                    self.status_text = text;
                }
                WorkerEvent::ResourcePackSelected(result) => {
                    self.busy = false;
                    match result {
                        Ok((path, name)) => {
                            self.resource_pack_label = format!(
                                "{}: {name}",
                                ui_text::get("Ресурси", "Resources")
                            );
                            self.manual_pack_path = Some(path);
                            self.manual_pack_name = Some(name);
                            self.auto_pack_path = None;
                            self.auto_pack_version = None;
                            let has_scene = self.gpu.as_ref().is_some_and(GpuContext::has_scene);
                            self.status_text = if has_scene {
                                ui_text::get(
                                    "Ресурсний пакет вибрано. Відкрийте схему ще раз, щоб перемалювати її з цими ресурсами.",
                                    "Resource archive selected. Reopen the schematic to render it with these resources.",
                                )
                                .to_owned()
                            } else {
                                ui_text::get(
                                    "Ресурсний пакет вибрано. Тепер відкрийте .schem або .mcstructure.",
                                    "Resource archive selected. Now open a .schem or .mcstructure file.",
                                )
                                .to_owned()
                            };
                        }
                        Err(message) => {
                            if !message.is_empty() {
                                self.status_text = message;
                            }
                        }
                    }
                }
                WorkerEvent::SchematicRead { file_name, result } => {
                    self.busy = false;
                    match result {
                        Ok((schematic, read_ms, read_alloc_bytes, catalog_outcome)) => {
                            let (catalog, catalog_problem) = match catalog_outcome {
                                Ok(cat) => (Some(cat), None),
                                Err(err) if err.is_empty() => (None, None),
                                Err(err) => (None, Some(err)),
                            };
                            let mut release_ids = catalog
                                .as_ref()
                                .map(|c| c.release_ids.clone())
                                .unwrap_or_default();
                            let suggested = if schematic.edition == Edition::Bedrock {
                                KNOWN_SAMPLE_VERSION.to_owned()
                            } else if schematic.data_version == Some(3700) {
                                KNOWN_SAMPLE_VERSION.to_owned()
                            } else {
                                catalog
                                    .as_ref()
                                    .map(|c| c.latest_release_id.clone())
                                    .unwrap_or_else(|| KNOWN_SAMPLE_VERSION.to_owned())
                            };
                            if !release_ids.iter().any(|id| id == KNOWN_SAMPLE_VERSION) {
                                release_ids.push(KNOWN_SAMPLE_VERSION.to_owned());
                            }
                            if !release_ids.iter().any(|id| id == &suggested) {
                                release_ids.insert(0, suggested.clone());
                            }

                            self.version_dialog = Some(PendingVersionDialog {
                                file_name,
                                schematic,
                                read_ms,
                                read_alloc_bytes,
                                catalog,
                                catalog_problem,
                                release_ids,
                                version_text: suggested,
                                validation_error: false,
                            });
                        }
                        Err(message) => {
                            if !message.is_empty() {
                                self.status_text = message;
                            }
                        }
                    }
                }
                WorkerEvent::SceneBuilt(boxed) => {
                    self.busy = false;
                    match *boxed {
                        Ok(loaded) => self.apply_loaded_scene(loaded),
                        Err(message) => {
                            self.status_text = message;
                        }
                    }
                }
                WorkerEvent::UpdateChecked { manual, result } => {
                    self.update_check_in_progress = false;
                    if let Some(update) = result.update {
                        let message = if ui_text::is_english() {
                            format!(
                                "Version {} is available; the current version is {}.",
                                update.version, self.current_version
                            )
                        } else {
                            format!(
                                "Доступна версія {}; поточна — {}.",
                                update.version, self.current_version
                            )
                        };
                        self.available_update = Some(update);
                        self.update_banner = Some(UpdateBanner {
                            severity: BannerSeverity::Info,
                            title: ui_text::get("Доступне оновлення", "Update available")
                                .to_owned(),
                            message,
                            action_label: Some(
                                ui_text::get(
                                    "Завантажити й встановити",
                                    "Download and install",
                                )
                                .to_owned(),
                            ),
                            action_enabled: true,
                        });
                    } else if manual {
                        if let Some(error) = result.error {
                            self.update_banner = Some(UpdateBanner {
                                severity: BannerSeverity::Warning,
                                title: ui_text::get(
                                    "Не вдалося перевірити оновлення",
                                    "Could not check for updates",
                                )
                                .to_owned(),
                                message: if ui_text::is_english() {
                                    format!("Check the internet connection and try again. {error}")
                                } else {
                                    format!(
                                        "Перевірте з'єднання з інтернетом і спробуйте ще раз. {error}"
                                    )
                                },
                                action_label: None,
                                action_enabled: false,
                            });
                        } else if let Some(latest) = result.latest_version
                            && latest > self.current_version
                        {
                            self.update_banner = Some(UpdateBanner {
                                severity: BannerSeverity::Warning,
                                title: ui_text::get(
                                    "Новіша версія без інсталятора",
                                    "Newer version without an installer",
                                )
                                .to_owned(),
                                message: if ui_text::is_english() {
                                    format!(
                                        "Version {latest} is available, but it has no Windows x64 installer."
                                    )
                                } else {
                                    format!(
                                        "Доступна версія {latest}, але в ній немає інсталятора Windows x64."
                                    )
                                },
                                action_label: None,
                                action_enabled: false,
                            });
                        } else {
                            self.update_banner = Some(UpdateBanner {
                                severity: BannerSeverity::Success,
                                title: ui_text::get("Оновлень немає", "No updates").to_owned(),
                                message: if ui_text::is_english() {
                                    format!(
                                        "You have the latest ShemBuild version, {}.",
                                        self.current_version
                                    )
                                } else {
                                    format!(
                                        "У вас остання версія ShemBuild {}.",
                                        self.current_version
                                    )
                                },
                                action_label: None,
                                action_enabled: false,
                            });
                        }
                    }
                }
                WorkerEvent::UpdateDownloadProgress(fraction) => {
                    let pct = (fraction * 100.0).round() as u32;
                    self.status_text = if ui_text::is_english() {
                        format!("Downloading update: {pct}%")
                    } else {
                        format!("Завантаження оновлення: {pct}%")
                    };
                }
                WorkerEvent::UpdateDownloaded(result) => {
                    self.update_download_in_progress = false;
                    match result {
                        Ok(installer_path) => {
                            self.status_text = ui_text::get(
                                "Оновлення завантажено й перевірено. Запускаю інсталятор…",
                                "The update was downloaded and verified. Starting the installer…",
                            )
                            .to_owned();
                            let launched = Command::new(&installer_path)
                                .args([
                                    "/SILENT",
                                    "/CLOSEAPPLICATIONS",
                                    "/FORCECLOSEAPPLICATIONS",
                                    "/NORESTART",
                                    "/RESTARTAPP=1",
                                ])
                                .spawn();
                            match launched {
                                Ok(_) => event_loop.exit(),
                                Err(error) => {
                                    self.show_update_install_error(&error.to_string());
                                }
                            }
                        }
                        Err(error) => {
                            self.show_update_install_error(&error);
                        }
                    }
                }
            }
        }
    }

    fn show_update_install_error(&mut self, error: &str) {
        self.update_banner = Some(UpdateBanner {
            severity: BannerSeverity::Error,
            title: ui_text::get(
                "Не вдалося встановити оновлення",
                "Could not install the update",
            )
            .to_owned(),
            message: if ui_text::is_english() {
                format!("Check the connection and try again. {error}")
            } else {
                format!("Перевірте з'єднання та спробуйте ще раз. {error}")
            },
            action_label: Some(ui_text::get("Спробувати ще раз", "Try again").to_owned()),
            action_enabled: true,
        });
    }

    fn apply_loaded_scene(&mut self, loaded: LoadedSceneResult) {
        let gpu_start = Instant::now();
        let dims = [
            loaded.schematic.width,
            loaded.schematic.height,
            loaded.schematic.length,
        ];
        let exposed_faces = loaded.built.faces;
        let build_ms = loaded.built.build_ms;
        let pack_name = loaded.built.resource_pack_name.clone();
        let missing_blocks = loaded.built.missing_blocks.clone();
        let not_rendered_blocks = loaded.built.not_rendered_blocks.clone();
        let unknown_properties = loaded.built.unknown_properties.clone();
        let is_bedrock = loaded.schematic.edition == Edition::Bedrock;

        let aspect = (self.last_viewport_rect_px[2] / self.last_viewport_rect_px[3].max(1.0))
            .max(0.01);
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.set_scene(loaded.built, dims, aspect);
        }
        let ui_ms = gpu_start.elapsed().as_secs_f64() * 1000.0;

        if !loaded.used_manual_pack
            && let Some(path) = loaded.auto_pack_path
        {
            self.auto_pack_path = Some(path);
            self.auto_pack_version = Some(loaded.version_id.clone());
            self.resource_pack_label = if ui_text::is_english() {
                format!("Automatic resources: Minecraft {}", loaded.version_id)
            } else {
                format!("Автоматичні ресурси: Minecraft {}", loaded.version_id)
            };
        }

        let name = loaded
            .schematic
            .name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&loaded.file_name);
        let data_version_line = match loaded.schematic.data_version {
            Some(v) => format!("DataVersion: {v}"),
            None => ui_text::get("DataVersion: не вказано", "DataVersion: not provided").to_owned(),
        };
        let [ox, oy, oz] = loaded.schematic.offset;
        self.structure_info = if is_bedrock {
            let palette_line = match loaded.schematic.palette_version {
                Some(v) => format!("{v}"),
                None => ui_text::get("не вказано", "not provided").to_owned(),
            };
            let origin_line = match loaded.schematic.world_origin {
                Some([x, y, z]) => format!("({x}, {y}, {z})"),
                None => ui_text::get("не вказано", "not provided").to_owned(),
            };
            if ui_text::is_english() {
                format!(
                    "{name}\nEdition: Bedrock Edition\nSize: {} × {} × {}\nWorld origin: {origin_line}\nFormat: Bedrock v{} · Palette version: {palette_line}\nBlock layers: {}\nResource version label: Minecraft {}",
                    loaded.schematic.width,
                    loaded.schematic.height,
                    loaded.schematic.length,
                    loaded.schematic.format_version,
                    loaded.schematic.block_layer_count,
                    loaded.version_id
                )
            } else {
                format!(
                    "{name}\nВидання: Bedrock Edition\nРозмір: {} × {} × {}\nПочаток у світі: {origin_line}\nФормат: Bedrock v{} · Версія палітри: {palette_line}\nШарів блоків: {}\nМітка версії ресурсів: Minecraft {}",
                    loaded.schematic.width,
                    loaded.schematic.height,
                    loaded.schematic.length,
                    loaded.schematic.format_version,
                    loaded.schematic.block_layer_count,
                    loaded.version_id
                )
            }
        } else if ui_text::is_english() {
            format!(
                "{name}\nEdition: Java Edition\nSize: {} × {} × {}\nLocal origin: (0, 0, 0)\nPaste offset: ({ox}, {oy}, {oz})\nSponge v{} · {data_version_line}\nResource version: Minecraft {}",
                loaded.schematic.width,
                loaded.schematic.height,
                loaded.schematic.length,
                loaded.schematic.format_version,
                loaded.version_id
            )
        } else {
            format!(
                "{name}\nВидання: Java Edition\nРозмір: {} × {} × {}\nЛокальний початок: (0, 0, 0)\nЗсув вставлення: ({ox}, {oy}, {oz})\nSponge v{} · {data_version_line}\nВерсія для ресурсів: Minecraft {}",
                loaded.schematic.width,
                loaded.schematic.height,
                loaded.schematic.length,
                loaded.schematic.format_version,
                loaded.version_id
            )
        };

        let material_counts = loaded.schematic.material_counts();
        let non_air = loaded.schematic.non_air_count();
        self.material_count_label = if ui_text::is_english() {
            format!(
                "Materials: {} · non-air blocks: {}",
                material_counts.len(),
                ui_text::format_thousands(non_air)
            )
        } else {
            format!(
                "Матеріалів: {} · непорожніх блоків: {}",
                material_counts.len(),
                ui_text::format_thousands(non_air)
            )
        };

        let mut sorted_materials: Vec<(String, u32)> = material_counts.into_iter().collect();
        sorted_materials.sort_by(|left, right| {
            right
                .1
                .cmp(&left.1)
                .then_with(|| left.0.cmp(&right.0))
        });
        self.materials = sorted_materials
            .into_iter()
            .map(|(key, count)| {
                format!("{key}  —  {}", ui_text::format_thousands(count as u64))
            })
            .collect();

        let missing_count: u64 = missing_blocks.values().map(|v| *v as u64).sum();
        let not_rendered_count: u64 = not_rendered_blocks.values().map(|v| *v as u64).sum();
        let unknown_property_count: u64 = unknown_properties.values().map(|v| *v as u64).sum();
        let extra_layer_blocks = loaded.schematic.extra_non_air_count();
        let mut missing_keys: Vec<&str> = missing_blocks.keys().map(String::as_str).collect();
        missing_keys.sort_unstable();
        let mut not_rendered_keys: Vec<&str> =
            not_rendered_blocks.keys().map(String::as_str).collect();
        not_rendered_keys.sort_unstable();
        let mut unknown_property_keys: Vec<&str> =
            unknown_properties.keys().map(String::as_str).collect();
        unknown_property_keys.sort_unstable();

        let mut notes = Vec::new();
        if missing_count > 0 {
            let sample = missing_keys
                .iter()
                .take(5)
                .copied()
                .collect::<Vec<_>>()
                .join(", ");
            notes.push(if ui_text::is_english() {
                format!(
                    "Missing model or texture for {} blocks (shown as checker placeholders): {sample}.",
                    ui_text::format_thousands(missing_count)
                )
            } else {
                format!(
                    "Немає моделі або текстури для {} блоків (показано як шахові заглушки): {sample}.",
                    ui_text::format_thousands(missing_count)
                )
            });
        }
        if unknown_property_count > 0 {
            let sample = unknown_property_keys
                .iter()
                .take(5)
                .copied()
                .collect::<Vec<_>>()
                .join(", ");
            notes.push(if ui_text::is_english() {
                format!(
                    "Unknown block properties in {} blocks (kept in the file, not applied while rendering): {sample}.",
                    ui_text::format_thousands(unknown_property_count)
                )
            } else {
                format!(
                    "Невідомі властивості блоків у {} блоків (збережені у файлі, не застосовані під час відображення): {sample}.",
                    ui_text::format_thousands(unknown_property_count)
                )
            });
        }
        if extra_layer_blocks > 0 {
            notes.push(if ui_text::is_english() {
                format!(
                    "Additional Bedrock block layers: {} non-air blocks (for example, waterlogged water) were rendered as overlays and included in the material list.",
                    ui_text::format_thousands(extra_layer_blocks)
                )
            } else {
                format!(
                    "Додаткові шари блоків Bedrock: {} непорожніх блоків (наприклад, вода у waterlogged-блоках) відображено як накладення й додано до списку матеріалів.",
                    ui_text::format_thousands(extra_layer_blocks)
                )
            });
        }
        if not_rendered_count > 0 {
            notes.push(if ui_text::is_english() {
                format!(
                    "Not displayed: {} blocks use special entity or fluid models (signs, beds, banners, water, and similar). Their data remains in the material list.",
                    ui_text::format_thousands(not_rendered_count)
                )
            } else {
                format!(
                    "Не відображено {} блоків зі спеціальними моделями або рідинами (таблички, ліжка, банери, вода тощо). Дані цих блоків залишаються у списку матеріалів.",
                    ui_text::format_thousands(not_rendered_count)
                )
            });
        }
        self.render_notes = notes.join("\n\n");

        let performance_warning = if exposed_faces > FACE_WARNING_THRESHOLD {
            if ui_text::is_english() {
                format!(
                    "Warning: more than {} exposed faces; rendering may be slow or unstable. ",
                    ui_text::format_thousands(FACE_WARNING_THRESHOLD as u64)
                )
            } else {
                format!(
                    "Попередження: понад {} відкритих граней; рендер може бути повільним або нестабільним. ",
                    ui_text::format_thousands(FACE_WARNING_THRESHOLD as u64)
                )
            }
        } else {
            String::new()
        };

        let resource_summary = if is_bedrock {
            if ui_text::is_english() {
                format!(
                    "Bedrock resource pack: {pack_name}. The Minecraft {} label was chosen by the user; the pack was not version-checked. ",
                    loaded.version_id
                )
            } else {
                format!(
                    "Ресурсний пакет Bedrock: {pack_name}. Мітку Minecraft {} вибрано користувачем; відповідність пакета версії не перевірена. ",
                    loaded.version_id
                )
            }
        } else if loaded.used_manual_pack {
            if ui_text::is_english() {
                format!(
                    "Resources: {pack_name}. Minecraft {} was selected separately; this archive was not version-checked. ",
                    loaded.version_id
                )
            } else {
                format!(
                    "Ресурси: {pack_name}. Версію Minecraft {} вибрано окремо; відповідність цього архіву не перевірена. ",
                    loaded.version_id
                )
            }
        } else if let Some(cached) = loaded.was_cached {
            if ui_text::is_english() {
                format!(
                    "{} Minecraft {} resources {}. ",
                    loaded.selection_note,
                    loaded.version_id,
                    if cached {
                        "loaded from cache"
                    } else {
                        "downloaded and verified"
                    }
                )
            } else {
                format!(
                    "{} Ресурси Minecraft {} {}. ",
                    loaded.selection_note,
                    loaded.version_id,
                    if cached {
                        "взято з кешу"
                    } else {
                        "завантажено й перевірено"
                    }
                )
            }
        } else if ui_text::is_english() {
            format!(
                "Minecraft {} resources are already open in this session. ",
                loaded.version_id
            )
        } else {
            format!(
                "Ресурси Minecraft {} уже відкрито в цьому сеансі. ",
                loaded.version_id
            )
        };

        let missing_summary = if missing_count == 0 {
            String::new()
        } else {
            let sample = missing_keys
                .iter()
                .take(3)
                .copied()
                .collect::<Vec<_>>()
                .join(", ");
            if ui_text::is_english() {
                format!(
                    " · model/texture missing for {} blocks ({sample})",
                    ui_text::format_thousands(missing_count)
                )
            } else {
                format!(
                    " · немає моделі/текстури для {} блоків ({sample})",
                    ui_text::format_thousands(missing_count)
                )
            }
        };

        let not_rendered_summary = if not_rendered_count == 0 {
            String::new()
        } else {
            let sample = not_rendered_keys
                .iter()
                .take(3)
                .copied()
                .collect::<Vec<_>>()
                .join(", ");
            if ui_text::is_english() {
                format!(
                    " · {} special-model/fluid blocks not displayed ({sample})",
                    ui_text::format_thousands(not_rendered_count)
                )
            } else {
                format!(
                    " · не відображено {} блоків спеціальних моделей/рідин ({sample})",
                    ui_text::format_thousands(not_rendered_count)
                )
            }
        };

        let unknown_property_summary = if unknown_property_count == 0 {
            String::new()
        } else {
            let sample = unknown_property_keys
                .iter()
                .take(3)
                .copied()
                .collect::<Vec<_>>()
                .join(", ");
            if ui_text::is_english() {
                format!(
                    " · unknown properties in {} blocks ({sample})",
                    ui_text::format_thousands(unknown_property_count)
                )
            } else {
                format!(
                    " · невідомі властивості у {} блоків ({sample})",
                    ui_text::format_thousands(unknown_property_count)
                )
            }
        };

        let edition_label = if is_bedrock {
            ui_text::get("Bedrock Edition", "Bedrock Edition")
        } else {
            ui_text::get("Java Edition", "Java Edition")
        };

        let lead = if ui_text::is_english() {
            format!(
                "{name} · {edition_label} · {} × {} × {} · {} blocks · format v{} · read {:.0} ms + build {build_ms:.0} ms · {} faces · GPU upload {ui_ms:.0} ms · about {:.1} MB allocated. ",
                loaded.schematic.width,
                loaded.schematic.height,
                loaded.schematic.length,
                ui_text::format_thousands(non_air),
                loaded.schematic.format_version,
                loaded.read_ms,
                ui_text::format_thousands(exposed_faces as u64),
                loaded.allocated_mb
            )
        } else {
            format!(
                "{name} · {edition_label} · {} × {} × {} · {} блоків · формат v{} · читання {:.0} мс + побудова {build_ms:.0} мс · {} граней · GPU-завантаження {ui_ms:.0} мс · виділено близько {:.1} МБ. ",
                loaded.schematic.width,
                loaded.schematic.height,
                loaded.schematic.length,
                ui_text::format_thousands(non_air),
                loaded.schematic.format_version,
                loaded.read_ms,
                ui_text::format_thousands(exposed_faces as u64),
                loaded.allocated_mb
            )
        };

        let tail = ui_text::get(
            "Вихідний файл не змінювався.",
            "The source file was not modified.",
        );
        self.status_text = format!(
            "{lead}{performance_warning}{resource_summary}{missing_summary}{not_rendered_summary}{unknown_property_summary} {tail}"
        );
    }

    fn build_ui(&mut self, ui: &mut egui::Ui) -> [f32; 4] {
        let ctx = self.egui_ctx.clone();
        let has_scene = self.gpu.as_ref().is_some_and(GpuContext::has_scene);
        let current_fps = self.gpu.as_ref().map(|g| g.current_fps).unwrap_or(0.0);

        let mut click_select_pack = false;
        let mut click_open_schem = false;
        let mut click_fit = false;
        let mut click_check_updates = false;
        let mut click_banner_install = false;
        let mut close_banner = false;

        if let Some(banner) = &self.update_banner {
            egui::Panel::top("update_info_bar")
                .frame(
                    egui::Frame::side_top_panel(ui.style())
                        .inner_margin(egui::Margin::symmetric(16, 8)),
                )
                .show(ui, |ui| {
                    let accent = match banner.severity {
                        BannerSeverity::Info => egui::Color32::from_rgb(0, 120, 212),
                        BannerSeverity::Success => egui::Color32::from_rgb(16, 124, 16),
                        BannerSeverity::Warning => egui::Color32::from_rgb(202, 138, 4),
                        BannerSeverity::Error => egui::Color32::from_rgb(196, 43, 28),
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(accent, "●");
                        ui.strong(&banner.title);
                        ui.label(&banner.message);
                        if let Some(label) = &banner.action_label
                            && ui
                                .add_enabled(banner.action_enabled, egui::Button::new(label))
                                .clicked()
                        {
                            click_banner_install = true;
                        }
                        if ui.small_button("✕").clicked() {
                            close_banner = true;
                        }
                    });
                });
        }
        if close_banner {
            self.update_banner = None;
        }

        egui::Panel::top("toolbar")
            .frame(
                egui::Frame::side_top_panel(ui.style())
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if ui
                        .add_enabled(
                            !self.busy,
                            egui::Button::new(ui_text::get(
                                "Вибрати архів ресурсів…",
                                "Choose resource archive…",
                            )),
                        )
                        .clicked()
                    {
                        click_select_pack = true;
                    }
                    if ui
                        .add_enabled(
                            !self.busy,
                            egui::Button::new(ui_text::get(
                                "Відкрити .schem / .mcstructure",
                                "Open .schem / .mcstructure",
                            )),
                        )
                        .clicked()
                    {
                        click_open_schem = true;
                    }
                    if ui
                        .add_enabled(
                            !self.busy && has_scene,
                            egui::Button::new(ui_text::get(
                                "Показати всю споруду",
                                "Fit structure",
                            )),
                        )
                        .clicked()
                    {
                        click_fit = true;
                    }
                    if ui
                        .add_enabled(
                            !self.update_check_in_progress && !self.update_download_in_progress,
                            egui::Button::new(ui_text::get("Оновлення", "Updates")),
                        )
                        .clicked()
                    {
                        click_check_updates = true;
                    }
                    ui.label(egui::RichText::new(&self.resource_pack_label).weak());
                });
            });

        egui::Panel::bottom("status_bar")
            .frame(
                egui::Frame::side_top_panel(ui.style())
                    .inner_margin(egui::Margin::symmetric(16, 9)),
            )
            .show(ui, |ui| {
                ui.label(&self.status_text);
            });

        egui::Panel::right("details_panel")
            .exact_size(320.0)
            .resizable(false)
            .frame(
                egui::Frame::side_top_panel(ui.style())
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(ui, |ui| {
                ui.heading(ui_text::get("Споруда", "Structure"));
                ui.add_space(4.0);
                ui.label(&self.structure_info);
                ui.add_space(12.0);
                ui.label(
                    egui::RichText::new(ui_text::get("Матеріали", "Materials"))
                        .size(16.0)
                        .strong(),
                );
                ui.label(egui::RichText::new(&self.material_count_label).weak());
                if !self.render_notes.is_empty() {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(&self.render_notes).weak());
                }
                ui.add_space(6.0);

                let row_height = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
                let available = (ui.available_height() - 42.0).max(120.0);
                egui::ScrollArea::vertical()
                    .max_height(available)
                    .auto_shrink([false, false])
                    .show_rows(ui, row_height, self.materials.len(), |ui, row_range| {
                        for row in row_range {
                            ui.label(&self.materials[row]);
                        }
                    });

                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(ui_text::get(
                        "Ctrl+O — відкрити схему · F — показати всю споруду",
                        "Ctrl+O — open schematic · F — fit structure",
                    ))
                    .weak(),
                );
            });

        let mut viewport_rect = egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(800.0, 600.0),
        );
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                viewport_rect = ui.max_rect();
                if has_scene && current_fps > 0.0 {
                    let badge_pos = viewport_rect.left_top() + egui::vec2(12.0, 10.0);
                    ui.painter().text(
                        badge_pos,
                        egui::Align2::LEFT_TOP,
                        format!("FPS: {current_fps:.0}"),
                        egui::FontId::proportional(13.0),
                        egui::Color32::from_rgba_unmultiplied(230, 234, 242, 210),
                    );
                }
            });

        self.show_version_modal(&ctx);
        self.show_update_confirm_modal(&ctx);

        let ppp = ctx.pixels_per_point();
        let viewport_px = [
            viewport_rect.min.x * ppp,
            viewport_rect.min.y * ppp,
            viewport_rect.width() * ppp,
            viewport_rect.height() * ppp,
        ];
        self.last_viewport_rect_px = viewport_px;

        if click_select_pack {
            self.start_select_resource_pack();
        }
        if click_open_schem {
            self.start_open_schematic_dialog();
        }
        if click_fit
            && let Some(gpu) = self.gpu.as_mut()
        {
            let aspect = (viewport_px[2] / viewport_px[3].max(1.0)).max(0.01);
            gpu.fit_scene(aspect);
        }
        if click_check_updates {
            self.start_check_updates(true);
        }
        if click_banner_install
            && let Some(update) = self.available_update.clone()
        {
            self.update_confirm_dialog = Some(PendingUpdateConfirm { update });
        }

        viewport_px
    }

    fn show_version_modal(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.version_dialog.take() else {
            return;
        };

        let mut confirm = false;
        let mut cancel = false;
        let has_manual_pack = self.manual_pack_path.is_some();
        let is_bedrock = dialog.schematic.edition == Edition::Bedrock;

        egui::Window::new(if is_bedrock {
            ui_text::get(
                "Підтвердіть видання й версію Minecraft",
                "Confirm Minecraft edition and version",
            )
        } else {
            ui_text::get(
                "Підтвердіть версію Minecraft",
                "Confirm Minecraft version",
            )
        })
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .default_width(440.0)
        .show(ctx, |ui| {
            let dv_text = if is_bedrock {
                let palette = dialog
                    .schematic
                    .palette_version
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| ui_text::get("не вказано", "not provided").to_owned());
                if ui_text::is_english() {
                    format!(
                        "Edition: Bedrock Edition. File format v{}. Palette version: {palette}.",
                        dialog.schematic.format_version
                    )
                } else {
                    format!(
                        "Видання: Bedrock Edition. Формат файлу v{}. Версія палітри: {palette}.",
                        dialog.schematic.format_version
                    )
                }
            } else {
                match dialog.schematic.data_version {
                    Some(v) => {
                        if ui_text::is_english() {
                            format!("Edition: Java Edition. DataVersion in file: {v}.")
                        } else {
                            format!("Видання: Java Edition. DataVersion у файлі: {v}.")
                        }
                    }
                    None => ui_text::get(
                        "Видання: Java Edition. У файлі немає DataVersion.",
                        "Edition: Java Edition. The file has no DataVersion.",
                    )
                    .to_owned(),
                }
            };
            let version_note = if is_bedrock {
                ui_text::get(
                    "Bedrock .mcstructure не містить Java DataVersion. Версія Minecraft тут — лише мітка для ресурсів; введіть її вручну. Для перегляду потрібен ZIP-ресурсний пакет Bedrock; автоматичне завантаження Bedrock-пакета не виконується.",
                    "Bedrock .mcstructure has no Java DataVersion. The Minecraft version here is only a label for resources; enter it manually. A Bedrock resource pack ZIP is required; the app does not download Bedrock packs automatically.",
                )
            } else if dialog.schematic.data_version == Some(3700) {
                ui_text::get(
                    "Це відома версія зі зразків проєкту. Перевірте й підтвердіть або виберіть іншу.",
                    "This is the known version associated with the project's sample files. Confirm it or choose another.",
                )
            } else {
                ui_text::get(
                    "Версію гри не вдалося визначити однозначно. Виберіть її вручну; показане значення є лише пропозицією.",
                    "The game version could not be identified. Choose it manually; the shown value is only a suggestion.",
                )
            };

            ui.label(dv_text);
            ui.add_space(4.0);
            ui.label(version_note);

            let catalog_note = if is_bedrock {
                if has_manual_pack {
                    ui_text::get(
                        "Ресурсний пакет Bedrock вибрано вручну; версія потрібна лише для підпису.",
                        "A Bedrock resource pack is selected manually; the version is only a label.",
                    )
                    .to_owned()
                } else {
                    ui_text::get(
                        "Ресурсний пакет Bedrock ще не вибрано. Якщо продовжити, застосунок повідомить про це; виберіть ZIP-архів ресурсного пакета Bedrock кнопкою вибору архіву ресурсів і знову відкрийте .mcstructure.",
                        "No Bedrock resource pack is selected yet. If you continue, the app will report this; choose a Bedrock resource pack ZIP using the resource archive button and reopen the .mcstructure.",
                    )
                    .to_owned()
                }
            } else if has_manual_pack {
                ui_text::get(
                    "Ресурси вибрано вручну; версія потрібна лише для підпису й не впливає на завантаження.",
                    "Resources are selected manually; the version is only a label and does not affect downloading.",
                )
                .to_owned()
            } else if let Some(problem) = &dialog.catalog_problem {
                if ui_text::is_english() {
                    "The release list could not be loaded. Enter an ID manually; automatic download requires an official Mojang stable release.".to_owned()
                } else {
                    format!(
                        "Список версій не завантажився ({problem}). Можна ввести ідентифікатор вручну; для автоматичного завантаження він має бути стабільним релізом Mojang."
                    )
                }
            } else if dialog.catalog.as_ref().is_some_and(|c| c.is_cached) {
                ui_text::get(
                    "Показую останній список релізів із локального кешу.",
                    "Showing the last release list saved in the local cache.",
                )
                .to_owned()
            } else {
                String::new()
            };
            if !catalog_note.is_empty() {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(catalog_note).weak());
            }

            ui.add_space(8.0);
            ui.label(ui_text::get("Стабільні версії", "Stable releases"));
            egui::ComboBox::from_id_salt("stable_releases_combo")
                .width(420.0)
                .selected_text(&dialog.version_text)
                .show_ui(ui, |ui| {
                    for id in &dialog.release_ids {
                        if ui
                            .selectable_label(&dialog.version_text == id, id)
                            .clicked()
                        {
                            dialog.version_text = id.clone();
                        }
                    }
                });

            ui.add_space(6.0);
            ui.label(ui_text::get(
                "Версія Minecraft для підтвердження",
                "Minecraft version to confirm",
            ));
            let text_response = ui.add(
                egui::TextEdit::singleline(&mut dialog.version_text)
                    .desired_width(420.0)
                    .hint_text(ui_text::get("Наприклад, 1.20.4", "For example, 1.20.4")),
            );
            if text_response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                confirm = true;
            }

            if dialog.validation_error {
                ui.add_space(4.0);
                ui.colored_label(
                    egui::Color32::from_rgb(220, 60, 50),
                    if is_bedrock {
                        ui_text::get(
                            "Введіть коректну версію Minecraft, наприклад 1.20.4.",
                            "Enter a valid Minecraft version, for example 1.20.4.",
                        )
                    } else {
                        ui_text::get(
                            "Введіть або виберіть стабільний реліз із офіційного списку.",
                            "Enter or choose a stable release from the official list.",
                        )
                    },
                );
            }

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui
                    .button(ui_text::get("Продовжити", "Continue"))
                    .clicked()
                {
                    confirm = true;
                }
                if ui.button(ui_text::get("Скасувати", "Cancel")).clicked() {
                    cancel = true;
                }
            });
        });

        if cancel {
            self.status_text = ui_text::get(
                "Відкриття скасовано. Поточний перегляд залишився без змін.",
                "Opening cancelled. The current view is unchanged.",
            )
            .to_owned();
            return;
        }

        if confirm {
            let selected = dialog.version_text.trim().to_owned();
            let missing_from_official = dialog
                .catalog
                .as_ref()
                .is_some_and(|c| !c.is_cached && !c.release_ids.iter().any(|id| id == &selected));
            if !resources::is_safe_version_id(&selected) || missing_from_official {
                dialog.validation_error = true;
                self.version_dialog = Some(dialog);
                return;
            }

            let selection_note = if is_bedrock {
                if ui_text::is_english() {
                    format!(
                        "Bedrock .mcstructure has no DataVersion; the Minecraft {selected} label was chosen by the user."
                    )
                } else {
                    format!(
                        "Bedrock .mcstructure не має DataVersion; мітку Minecraft {selected} вибрав користувач."
                    )
                }
            } else if dialog.schematic.data_version == Some(3700)
                && selected == KNOWN_SAMPLE_VERSION
            {
                if ui_text::is_english() {
                    format!(
                        "DataVersion 3700 is associated with the Minecraft {selected} sample files; the user confirmed the version."
                    )
                } else {
                    format!(
                        "DataVersion 3700 зіставлено зі зразками Minecraft {selected}; версію підтверджено користувачем."
                    )
                }
            } else if ui_text::is_english() {
                format!(
                    "Minecraft {selected} was selected by the user; this file's DataVersion has no verified mapping."
                )
            } else {
                format!(
                    "Версію Minecraft {selected} вибрано користувачем; DataVersion файлу не має підтвердженого зіставлення."
                )
            };

            self.start_build_scene(
                dialog.file_name,
                dialog.schematic,
                dialog.read_ms,
                dialog.read_alloc_bytes,
                selected,
                selection_note,
            );
            return;
        }

        self.version_dialog = Some(dialog);
    }

    fn show_update_confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.update_confirm_dialog.take() else {
            return;
        };

        let mut accept = false;
        let mut cancel = false;
        let title = if ui_text::is_english() {
            format!("Install ShemBuild {}?", dialog.update.version)
        } else {
            format!("Встановити ShemBuild {}?", dialog.update.version)
        };

        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .default_width(480.0)
            .show(ctx, |ui| {
                let summary = if ui_text::is_english() {
                    format!(
                        "Current version: {}. Version {} will be installed.",
                        self.current_version, dialog.update.version
                    )
                } else {
                    format!(
                        "Поточна версія: {}. Буде встановлено {}.",
                        self.current_version, dialog.update.version
                    )
                };
                ui.label(summary);
                if dialog.update.is_prerelease {
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(ui_text::get(
                            "Це попередня (prerelease) версія. Збережіть потрібні файли перед оновленням.",
                            "This is a prerelease version. Save any important files before updating.",
                        ))
                        .weak(),
                    );
                }
                ui.add_space(8.0);
                egui::ScrollArea::vertical()
                    .max_height(300.0)
                    .show(ui, |ui| {
                        let notes = if dialog.update.notes.trim().is_empty() {
                            ui_text::get(
                                "Нотатки до релізу відсутні.",
                                "No release notes were provided.",
                            )
                        } else {
                            dialog.update.notes.as_str()
                        };
                        ui.label(notes);
                    });
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(ui_text::get(
                            "Завантажити й встановити",
                            "Download and install",
                        ))
                        .clicked()
                    {
                        accept = true;
                    }
                    if ui.button(ui_text::get("Пізніше", "Later")).clicked() {
                        cancel = true;
                    }
                });
            });

        if accept {
            self.start_download_update(dialog.update);
        } else if !cancel {
            self.update_confirm_dialog = Some(dialog);
        }
    }

    fn pointer_in_viewport(&self, x: f32, y: f32) -> bool {
        let [vx, vy, vw, vh] = self.last_viewport_rect_px;
        x >= vx && x <= vx + vw && y >= vy && y <= vy + vh
    }
}

impl ApplicationHandler for ShemBuildApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        let title = ui_text::get(
            "ShemBuild — переглядач схем",
            "ShemBuild — Schematic Viewer",
        );
        let window = match event_loop.create_window(
            Window::default_attributes()
                .with_title(title)
                .with_inner_size(winit::dpi::LogicalSize::new(1360.0, 840.0)),
        ) {
            Ok(window) => Arc::new(window),
            Err(error) => {
                eprintln!("Cannot create the window: {error}");
                event_loop.exit();
                return;
            }
        };

        apply_theme(&self.egui_ctx, window.theme());
        let egui_state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            window.as_ref(),
            Some(window.scale_factor() as f32),
            window.theme(),
            None,
        );
        let display = event_loop.owned_display_handle();
        match pollster::block_on(GpuContext::new(display, window.clone())) {
            Ok(gpu) => {
                self.egui_state = Some(egui_state);
                self.gpu = Some(gpu);
                if let Some(initial) = self.initial_file.take() {
                    self.start_open_schematic_path(initial);
                }
                window.request_redraw();
            }
            Err(error) => {
                eprintln!("{error:#}");
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        self.process_worker_events(event_loop);
        if !self.auto_update_triggered
            && self.auto_update_started_at.elapsed() >= Duration::from_secs(3)
        {
            self.auto_update_triggered = true;
            self.start_check_updates(false);
        }

        if let WindowEvent::ThemeChanged(theme) = &event {
            apply_theme(&self.egui_ctx, Some(*theme));
        }

        if let (Some(egui_state), Some(gpu)) = (self.egui_state.as_mut(), self.gpu.as_ref()) {
            let _ = egui_state.on_window_event(gpu.window.as_ref(), &event);
        }

        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.resize(size);
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::RedrawRequested => {
                let Some(mut egui_state) = self.egui_state.take() else {
                    return;
                };
                let Some(window) = self.gpu.as_ref().map(|g| g.window.clone()) else {
                    self.egui_state = Some(egui_state);
                    return;
                };
                let raw_input = egui_state.take_egui_input(window.as_ref());
                let egui_ctx = self.egui_ctx.clone();
                let mut viewport_px = [0.0; 4];
                let mut full_output = egui_ctx.run_ui(raw_input, |ui| {
                    viewport_px = self.build_ui(ui);
                });

                egui_state.handle_platform_output(window.as_ref(), full_output.platform_output);
                let paint_jobs = self
                    .egui_ctx
                    .tessellate(full_output.shapes, full_output.pixels_per_point);
                if let Some(gpu) = self.gpu.as_mut() {
                    let screen_descriptor = egui_wgpu::ScreenDescriptor {
                        size_in_pixels: [gpu.config.width, gpu.config.height],
                        pixels_per_point: full_output.pixels_per_point,
                    };
                    gpu.render_frame(
                        viewport_px,
                        &paint_jobs,
                        &full_output.textures_delta,
                        &screen_descriptor,
                    );
                    gpu.window.request_redraw();
                }
                // If the GPU context is unavailable or a surface acquisition
                // failed, discard any remaining egui texture deltas instead of
                // letting epaint panic when they are dropped.
                full_output.textures_delta.clear();
                self.egui_state = Some(egui_state);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                // The central panel is the 3D viewport itself, so egui reports the pointer
                // as over its UI there. Camera input is gated by our own viewport rect and
                // modal checks instead; the surrounding panels lie outside that rect.
                if state != ElementState::Pressed {
                    self.drag_mode = DragMode::None;
                } else if self.version_dialog.is_none()
                    && self.update_confirm_dialog.is_none()
                    && self.pointer_in_viewport(self.last_cursor.0, self.last_cursor.1)
                {
                    self.drag_mode = match button {
                        MouseButton::Left => DragMode::Orbit,
                        MouseButton::Right | MouseButton::Middle => DragMode::Pan,
                        _ => DragMode::None,
                    };
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (last_x, last_y) = self.last_cursor;
                let delta_x = position.x as f32 - last_x;
                let delta_y = position.y as f32 - last_y;
                self.last_cursor = (position.x as f32, position.y as f32);
                if let Some(gpu) = self.gpu.as_mut() {
                    match self.drag_mode {
                        DragMode::Orbit => gpu.camera.orbit(delta_x, delta_y),
                        DragMode::Pan => gpu.camera.pan(delta_x, delta_y),
                        DragMode::None => {}
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.version_dialog.is_none()
                    && self.update_confirm_dialog.is_none()
                    && self.pointer_in_viewport(self.last_cursor.0, self.last_cursor.1)
                    && let Some(gpu) = self.gpu.as_mut()
                {
                    let amount = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y,
                        MouseScrollDelta::PixelDelta(position) => position.y as f32 / 50.0,
                    };
                    gpu.camera.zoom(amount);
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let modal_open =
                    self.version_dialog.is_some() || self.update_confirm_dialog.is_some();
                if !modal_open && !self.egui_ctx.egui_wants_keyboard_input() {
                    match event.physical_key {
                        PhysicalKey::Code(KeyCode::KeyO)
                            if self.modifiers.control_key() && !self.busy =>
                        {
                            self.start_open_schematic_dialog();
                        }
                        PhysicalKey::Code(KeyCode::KeyF | KeyCode::KeyR) if !self.busy => {
                            if let Some(gpu) = self.gpu.as_mut() {
                                let aspect = (self.last_viewport_rect_px[2]
                                    / self.last_viewport_rect_px[3].max(1.0))
                                .max(0.01);
                                gpu.fit_scene(aspect);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

fn read_schematic_on_worker(path: PathBuf, has_manual_pack: bool, tx: Sender<WorkerEvent>) {
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("schematic.schem")
        .to_owned();
    let _ = tx.send(WorkerEvent::Status(if ui_text::is_english() {
        format!("Reading {file_name}…")
    } else {
        format!("Читаю {file_name}…")
    }));

    let read_start = Instant::now();
    let read_alloc_before = alloc::allocated_bytes();
    let schematic = match schematic::read(&path) {
        Ok(schematic) => schematic,
        Err(error) => {
            let msg = if ui_text::is_english() {
                format!(
                    "Could not open the schematic. Supported files: GZip Sponge Java Edition .schem v2/v3 and Bedrock Edition .mcstructure v1/v2; the file may be damaged, unsupported, or exceed a prototype limit. Choose another file. ({error})"
                )
            } else {
                format!("Не вдалося відкрити схему: {error}")
            };
            let _ = tx.send(WorkerEvent::SchematicRead {
                file_name,
                result: Err(msg),
            });
            return;
        }
    };
    let read_ms = read_start.elapsed().as_secs_f64() * 1000.0;
    let read_alloc_bytes = alloc::allocated_bytes() - read_alloc_before;

    let catalog_result = if schematic.edition == Edition::Bedrock {
        Err(String::new())
    } else if has_manual_pack {
        resources::get_cached_release_catalog().ok_or_else(String::new)
    } else {
        let _ = tx.send(WorkerEvent::Status(
            ui_text::get(
                "Перевіряю список стабільних версій Minecraft…",
                "Checking the list of stable Minecraft releases…",
            )
            .to_owned(),
        ));
        resources::get_stable_release_catalog(None).map_err(|e| e.to_string())
    };

    let _ = tx.send(WorkerEvent::SchematicRead {
        file_name,
        result: Ok((schematic, read_ms, read_alloc_bytes, catalog_result)),
    });
}

fn format_resource_error(error: &str) -> String {
    if ui_text::is_english() {
        format!(
            "The selected resource archive is invalid, incomplete, or does not match the schematic edition. Choose a full Minecraft Java client JAR for .schem, or a Bedrock resource pack ZIP with blocks.json and textures/terrain_texture.json for .mcstructure. ({error})"
        )
    } else {
        format!(
            "Помилка ресурсного пакета: архів пошкоджений, неповний або не відповідає виданню схеми. Для .schem виберіть повний Java client JAR, для .mcstructure — ZIP-ресурсний пакет Bedrock із blocks.json і textures/terrain_texture.json. ({error})"
        )
    }
}

fn format_scene_error(error: &str) -> String {
    if error.contains("Invalid JSON") {
        ui_text::get(
            "Ресурсний пакет містить некоректний JSON у файлі моделі або стану блока. Виберіть інший пакет.",
            "The resource archive contains invalid JSON in a model or block-state file. Choose another archive.",
        )
        .to_owned()
    } else if ui_text::is_english() {
        format!(
            "Could not display the schematic because an unexpected rendering error occurred ({error}). Choose another file or resource archive."
        )
    } else {
        format!("Не вдалося показати схему: {error}")
    }
}

fn configure_fonts(ctx: &egui::Context) {
    let font_path = PathBuf::from(r"C:\Windows\Fonts\segoeui.ttf");
    let Ok(bytes) = std::fs::read(&font_path) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "segoe_ui".to_owned(),
        Arc::new(egui::FontData::from_owned(bytes)),
    );
    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        family.insert(0, "segoe_ui".to_owned());
    }
    ctx.set_fonts(fonts);
}

fn apply_theme(ctx: &egui::Context, theme: Option<Theme>) {
    let preference = match theme {
        Some(Theme::Light) => egui::ThemePreference::Light,
        _ => egui::ThemePreference::Dark,
    };
    ctx.set_theme(preference);
}
