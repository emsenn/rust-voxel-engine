//! The browser client: everything that happens on the main thread.
//!
//! The client is the other half of the conversation defined in
//! [`rve_protocol::client`]. It owns no game state: it draws what the
//! simulation worker sends, and sends back where the player is and what they
//! do. The page around the canvas (hotbar, log, mod list) is not drawn here;
//! the page supplies a callback and is told what it needs to know.

mod renderer;

use std::{cell::RefCell, collections::HashMap, collections::HashSet, rc::Rc};

use glam::Vec3;
use js_sys::{Array, Function, Object, Reflect, Uint8Array};
use renderer::{Cube, FrameStats, Renderer, Scene};
use rve_protocol::{
    BlockDef, BlockId, Bytes, LogLevel,
    calendar::{Date, START_TICK},
    client::{
        Action, ClientToSim, EntityState, MachineInput, MachinePower, ModStatus, PROTOCOL_VERSION, STEPS, SimStats,
        SimToClient, Target,
    },
    decode, encode,
};
use rve_voxel::CHUNK_SIZE;
use wasm_bindgen::prelude::*;
use web_sys::{HtmlCanvasElement, KeyboardEvent, MessageEvent, MouseEvent, WheelEvent, Worker};

const FLY_SPEED: f32 = 14.0;
const SPRINT_FACTOR: f32 = 4.0;
const MOUSE_SENSITIVITY: f32 = 0.0022;
/// Largest mouse movement, in pixels per event, taken at face value.
const MAX_MOUSE_STEP: f32 = 300.0;
const POSE_INTERVAL_MILLIS: f64 = 50.0;
const STATS_INTERVAL_MILLIS: f64 = 250.0;

/// A running engine, as seen from the page's JavaScript.
#[wasm_bindgen]
pub struct Engine {
    app: Rc<RefCell<App>>,
}

#[wasm_bindgen]
impl Engine {
    /// Starts rendering to `canvas` and talking to the simulation `worker`.
    ///
    /// `on_event(kind, detail)` is called with things the page may want to
    /// show: `"registry"`, `"select"`, `"log"`, `"announce"`, `"mod"` (a
    /// mod's `id`, its `state` and, once loaded, what its manifest says),
    /// `"terminal"` (the screen of the in-game machine the player is using),
    /// `"terminal-closed"` and `"stats"`.
    pub async fn start(
        canvas: HtmlCanvasElement,
        worker: Worker,
        view_radius: u8,
        on_event: Function,
    ) -> Result<Engine, JsValue> {
        console_error_panic_hook::set_once();
        let renderer = Renderer::new(canvas.clone()).await?;
        let app = Rc::new(RefCell::new(App {
            renderer,
            canvas,
            worker,
            on_event,
            view_radius,
            camera: Camera { pos: Vec3::new(0.0, 80.0, 0.0), yaw: 0.0, pitch: -0.25 },
            keys: HashSet::new(),
            registry: Vec::new(),
            hotbar: Vec::new(),
            selected: 0,
            entities: Entities::default(),
            target: None,
            sim_stats: SimStats::default(),
            tick: START_TICK,
            tick_millis: 50.0,
            last_frame: None,
            last_pose: 0.0,
            last_stats: 0.0,
            frames: 0,
            cubes: Vec::new(),
        }));
        listen(&app)?;
        app.borrow().send(ClientToSim::Hello { protocol: PROTOCOL_VERSION, view_radius });
        Ok(Engine { app })
    }

    /// Loads a mod from the bytes of its `.wasm` file. The mod's id comes
    /// from the manifest inside; a running mod with the same id is replaced.
    /// The outcome arrives as a `"mod"` event.
    pub fn load_mod(&self, wasm: Vec<u8>) {
        self.app.borrow().send(ClientToSim::LoadMod { wasm: Bytes(wasm) });
    }

    pub fn unload_mod(&self, id: String) {
        self.app.borrow().send(ClientToSim::UnloadMod { id });
    }

    /// Chooses the hotbar slot that right-click places.
    pub fn select(&self, slot: usize) {
        self.app.borrow_mut().select(slot as isize);
    }

    /// Moves the camera. Angles are in radians; a yaw of 0 faces -Z.
    pub fn set_camera(&self, x: f32, y: f32, z: f32, yaw: f32, pitch: f32) {
        let mut app = self.app.borrow_mut();
        app.camera = Camera { pos: Vec3::new(x, y, z), yaw, pitch: pitch.clamp(-1.55, 1.55) };
    }

    /// The camera's position and angles: `[x, y, z, yaw, pitch]`.
    pub fn camera(&self) -> Vec<f32> {
        let camera = self.app.borrow().camera;
        vec![camera.pos.x, camera.pos.y, camera.pos.z, camera.yaw, camera.pitch]
    }

    /// Does something at the terminal of an in-game machine the player has
    /// open. `kind` is `"key"` (with a key name such as `"enter"` or
    /// `"ctrl-s"`), `"text"`, `"paste"`, `"boot"`, `"safe-boot"`,
    /// `"shutdown"` or `"close"`; `text` goes with the first three.
    pub fn machine_input(&self, machine: f64, kind: &str, text: String) {
        let input = match kind {
            "key" => MachineInput::Key(text),
            "text" => MachineInput::Text(text),
            "paste" => MachineInput::Paste(text),
            "boot" => MachineInput::Boot { safe_mode: false },
            "safe-boot" => MachineInput::Boot { safe_mode: true },
            "shutdown" => MachineInput::Shutdown,
            "close" => MachineInput::Close,
            _ => return,
        };
        self.app.borrow().send(ClientToSim::Machine { machine: machine as u64, input });
    }

    /// Breaks the block in the crosshair, or places the selected block
    /// against it. The same as a left or right click.
    pub fn interact(&self, place: bool) {
        self.app.borrow_mut().interact(place);
    }
}

#[derive(Clone, Copy)]
struct Camera {
    pos: Vec3,
    yaw: f32,
    pitch: f32,
}

impl Camera {
    fn forward(&self) -> Vec3 {
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        let (sin_pitch, cos_pitch) = self.pitch.sin_cos();
        Vec3::new(sin_yaw * cos_pitch, sin_pitch, -cos_yaw * cos_pitch)
    }
}

/// The two most recent entity snapshots. Drawing interpolates between them,
/// so motion is smooth at any frame rate even though the simulation only
/// reports twenty times a second.
#[derive(Default)]
struct Entities {
    previous: HashMap<u64, [f32; 3]>,
    current: Vec<EntityState>,
    received: f64,
}

struct App {
    renderer: Renderer,
    canvas: HtmlCanvasElement,
    worker: Worker,
    on_event: Function,
    view_radius: u8,
    camera: Camera,
    keys: HashSet<String>,
    registry: Vec<BlockDef>,
    /// Blocks that can be placed, in the order the page shows them.
    hotbar: Vec<BlockId>,
    selected: usize,
    entities: Entities,
    target: Option<Target>,
    sim_stats: SimStats,
    /// The simulation's clock, as of the last snapshot.
    tick: u64,
    tick_millis: f64,
    last_frame: Option<f64>,
    last_pose: f64,
    last_stats: f64,
    frames: u32,
    /// Scratch space reused every frame.
    cubes: Vec<Cube>,
}

impl App {
    /// Posts a message to the simulation. The worker script queues whatever
    /// arrives before the simulation has finished loading.
    fn send(&self, msg: ClientToSim) {
        let buffer = Uint8Array::from(encode(&msg).as_slice()).buffer();
        if let Err(error) = self.worker.post_message_with_transfer(&buffer, &Array::of1(&buffer)) {
            web_sys::console::error_2(&"could not post to the simulation".into(), &error);
        }
    }

    fn emit(&self, kind: &str, detail: &JsValue) {
        if let Err(error) = self.on_event.call2(&JsValue::NULL, &kind.into(), detail) {
            web_sys::console::error_2(&"the page's event callback threw".into(), &error);
        }
    }

    fn on_worker_message(&mut self, data: JsValue) {
        match decode::<SimToClient>(&Uint8Array::new(&data).to_vec()) {
            Ok(msg) => self.on_sim_message(msg),
            Err(error) => web_sys::console::warn_1(&format!("ignored a message from the simulation: {error}").into()),
        }
    }

    fn on_sim_message(&mut self, msg: SimToClient) {
        match msg {
            SimToClient::Welcome { spawn, dir, tick_millis, .. } => {
                self.camera.pos = Vec3::from(spawn);
                self.camera.yaw = dir[0].atan2(-dir[2]);
                self.camera.pitch = dir[1].clamp(-1.0, 1.0).asin().clamp(-1.55, 1.55);
                self.tick_millis = f64::from(tick_millis);
            }
            SimToClient::Refused { protocol } => {
                let text = format!(
                    "The page speaks version {PROTOCOL_VERSION} of the engine's protocol and the simulation \
                     version {protocol}: they come from different builds. Reload the page."
                );
                self.emit(
                    "log",
                    &object(&[("source", "page".into()), ("level", "error".into()), ("text", text.into())]),
                );
            }
            SimToClient::Registry { blocks } => {
                let selected = self.hotbar.get(self.selected).copied();
                self.registry = blocks;
                self.hotbar = (1..self.registry.len()).map(|id| BlockId(id as u16)).collect();
                self.selected = selected.and_then(|id| self.hotbar.iter().position(|b| *b == id)).unwrap_or(0);
                let slots: Array = self
                    .hotbar
                    .iter()
                    .map(|id| {
                        let def = &self.registry[id.0 as usize];
                        let color = def.top_color.unwrap_or(def.color);
                        object(&[
                            ("name", def.name.as_str().into()),
                            ("color", format!("rgb({}, {}, {})", color[0], color[1], color[2]).into()),
                            ("glow", def.glow.into()),
                        ])
                    })
                    .collect();
                self.emit("registry", &slots);
                self.emit("select", &(self.selected as u32).into());
            }
            SimToClient::ChunkMesh { pos, vertices } => self.renderer.set_chunk(pos, &vertices.0),
            SimToClient::ChunkUnload { pos } => self.renderer.remove_chunk(pos),
            SimToClient::Snapshot(snapshot) => {
                let entities = &mut self.entities;
                entities.previous.clear();
                entities.previous.extend(entities.current.iter().map(|e| (e.id, e.pos)));
                entities.current = snapshot.entities;
                entities.received = now();
                self.target = snapshot.target;
                self.sim_stats = snapshot.stats;
                self.tick = snapshot.tick;
            }
            SimToClient::Log { source, level, text } => {
                let level = match level {
                    LogLevel::Debug => "debug",
                    LogLevel::Info => "info",
                    LogLevel::Warn => "warn",
                    LogLevel::Error => "error",
                };
                self.emit("log", &object(&[("source", source.into()), ("level", level.into()), ("text", text.into())]));
            }
            SimToClient::Announce { source, text } => {
                self.emit("announce", &object(&[("source", source.into()), ("text", text.into())]));
            }
            SimToClient::ModStatus { id, status } => {
                let mut fields = vec![("id", JsValue::from(id))];
                let (state, reason) = match status {
                    ModStatus::Loaded(info) => {
                        let permissions: Array = info.permissions.iter().map(|p| JsValue::from(p.as_str())).collect();
                        fields.extend([
                            ("name", info.name.into()),
                            ("version", info.version.into()),
                            ("description", info.description.into()),
                            ("permissions", permissions.into()),
                        ]);
                        ("loaded", String::new())
                    }
                    ModStatus::Unloaded => ("unloaded", String::new()),
                    ModStatus::Restarted { reason } => ("restarted", reason),
                    ModStatus::Failed { reason } => ("failed", reason),
                };
                fields.extend([("state", state.into()), ("reason", reason.into())]);
                self.emit("mod", &object(&fields));
            }
            SimToClient::Terminal { machine, screen } => {
                // The player's hands are on another keyboard now.
                self.keys.clear();
                let power = match screen.power {
                    MachinePower::Off => "off",
                    MachinePower::On => "on",
                    MachinePower::Halted => "halted",
                };
                let cursor = screen.cursor.map_or(JsValue::NULL, |(x, y)| Array::of2(&x.into(), &y.into()).into());
                self.emit(
                    "terminal",
                    &object(&[
                        ("machine", (machine as f64).into()),
                        ("width", screen.width.into()),
                        ("height", screen.height.into()),
                        ("text", screen.text.into()),
                        ("colors", Uint8Array::from(screen.colors.0.as_slice()).into()),
                        ("cursor", cursor),
                        ("power", power.into()),
                        ("label", screen.label.into()),
                        ("kind", screen.kind.into()),
                    ]),
                );
            }
            SimToClient::TerminalClosed { machine } => {
                self.emit("terminal-closed", &object(&[("machine", (machine as f64).into())]));
            }
        }
    }

    fn select(&mut self, slot: isize) {
        if self.hotbar.is_empty() {
            return;
        }
        self.selected = slot.rem_euclid(self.hotbar.len() as isize) as usize;
        self.emit("select", &(self.selected as u32).into());
    }

    fn interact(&mut self, place: bool) {
        let action = if place {
            match self.hotbar.get(self.selected) {
                Some(block) => Action::Place(*block),
                None => return,
            }
        } else {
            Action::Break
        };
        let (origin, dir) = (self.camera.pos.to_array(), self.camera.forward().to_array());
        // Holding shift places against a block that would otherwise be used.
        let sneak = self.keys.contains("ShiftLeft") || self.keys.contains("ShiftRight");
        self.send(ClientToSim::Interact { origin, dir, action, sneak });
    }

    fn look(&mut self, dx: f32, dy: f32) {
        // Browsers occasionally report one enormous movement, typically
        // right after the mouse is captured. Nobody turns that fast.
        if dx.abs() > MAX_MOUSE_STEP || dy.abs() > MAX_MOUSE_STEP {
            return;
        }
        self.camera.yaw += dx * MOUSE_SENSITIVITY;
        self.camera.pitch = (self.camera.pitch - dy * MOUSE_SENSITIVITY).clamp(-1.55, 1.55);
    }

    fn frame(&mut self, time: f64) {
        let dt = self.last_frame.map_or(0.0, |last| ((time - last) / 1000.0).min(0.1) as f32);
        self.last_frame = Some(time);
        self.fly(dt);

        if time - self.last_pose >= POSE_INTERVAL_MILLIS {
            self.last_pose = time;
            self.send(ClientToSim::Pose { pos: self.camera.pos.to_array(), dir: self.camera.forward().to_array() });
        }

        // Follow the size the page's layout gives the canvas.
        let scale = web_sys::window().map_or(1.0, |w| w.device_pixel_ratio());
        let (width, height) = (
            (f64::from(self.canvas.client_width()) * scale) as u32,
            (f64::from(self.canvas.client_height()) * scale) as u32,
        );
        if width > 0 && height > 0 && (self.canvas.width(), self.canvas.height()) != (width, height) {
            self.canvas.set_width(width);
            self.canvas.set_height(height);
        }
        self.renderer.resize(self.canvas.width(), self.canvas.height());

        let blend = (((now() - self.entities.received) / self.tick_millis) as f32).clamp(0.0, 1.0);
        self.cubes.clear();
        for entity in &self.entities.current {
            let to = Vec3::from(entity.pos);
            let from = self.entities.previous.get(&entity.id).map_or(to, |p| Vec3::from(*p));
            let def = self.registry.get(entity.block.0 as usize);
            let color = def.map_or([255, 0, 255], |d| d.color);
            let glow = if def.is_some_and(|d| d.glow) { 255 } else { 0 };
            self.cubes.push(Cube {
                center: from.lerp(to, blend).to_array(),
                size: entity.scale,
                color: [color[0], color[1], color[2], glow],
            });
        }
        let stats = self.renderer.render(&Scene {
            eye: self.camera.pos,
            forward: self.camera.forward(),
            view_distance: f32::from(self.view_radius) * CHUNK_SIZE as f32,
            cubes: &self.cubes,
            outline: self.target.map(|t| [t.pos.x, t.pos.y, t.pos.z]),
            daylight: Date(self.tick).daylight(),
        });

        self.frames += 1;
        if time - self.last_stats >= STATS_INTERVAL_MILLIS {
            self.report(time, stats);
        }
    }

    fn fly(&mut self, dt: f32) {
        let held = |code: &str| self.keys.contains(code);
        let axis =
            |positive: &str, negative: &str| f32::from(u8::from(held(positive))) - f32::from(u8::from(held(negative)));
        let forward = self.camera.forward();
        let ahead = Vec3::new(forward.x, 0.0, forward.z).normalize_or_zero();
        let right = Vec3::new(-ahead.z, 0.0, ahead.x);
        let rise = f32::from(u8::from(held("Space") || held("KeyE"))) - f32::from(u8::from(held("KeyQ")));
        let direction = ahead * axis("KeyW", "KeyS") + right * axis("KeyD", "KeyA") + Vec3::Y * rise;
        let sprint = if held("ShiftLeft") || held("ShiftRight") { SPRINT_FACTOR } else { 1.0 };
        self.camera.pos += direction.normalize_or_zero() * FLY_SPEED * sprint * dt;
    }

    /// Tells the page how things are going.
    fn report(&mut self, time: f64, frame: FrameStats) {
        let fps = f64::from(self.frames) * 1000.0 / (time - self.last_stats);
        self.frames = 0;
        self.last_stats = time;
        let target = self.target.and_then(|t| self.registry.get(t.block.0 as usize)).map(|d| d.name.as_str());
        let sim = self.sim_stats;
        self.emit(
            "stats",
            &object(&[
                ("fps", fps.round().into()),
                ("backend", self.renderer.backend().into()),
                ("position", Array::from_iter(self.camera.pos.to_array().map(|v| JsValue::from(v.floor()))).into()),
                ("target", target.map_or(JsValue::NULL, JsValue::from)),
                ("chunksDrawn", frame.chunks_drawn.into()),
                ("chunksMeshed", frame.chunks_total.into()),
                ("quadsDrawn", frame.quads_drawn.into()),
                ("chunksLoaded", sim.chunks_loaded.into()),
                ("chunksPending", sim.chunks_pending.into()),
                ("entities", sim.entities.into()),
                ("mods", sim.mods.into()),
                ("machines", sim.machines.into()),
                ("season", Date(self.tick).season().name().into()),
                ("day", (Date(self.tick).day_of_year() as u32 + 1).into()),
                ("hour", f64::from(Date(self.tick).hour()).into()),
                ("tickMillis", (f64::from(sim.tick_micros) / 1000.0).into()),
                (
                    "steps",
                    Array::from_iter(STEPS.iter().zip(sim.step_micros).map(|(name, micros)| {
                        JsValue::from(Array::of2(&(*name).into(), &(f64::from(micros) / 1000.0).into()))
                    }))
                    .into(),
                ),
            ]),
        );
    }
}

fn now() -> f64 {
    web_sys::window().and_then(|w| w.performance()).map_or(0.0, |p| p.now())
}

fn object(fields: &[(&str, JsValue)]) -> JsValue {
    let object = Object::new();
    for (key, value) in fields {
        // Setting a property on a plain object cannot fail.
        let _ = Reflect::set(&object, &(*key).into(), value);
    }
    object.into()
}

/// Wires browser events to the app. The closures live for the life of the
/// page, so they are deliberately leaked.
fn listen(app: &Rc<RefCell<App>>) -> Result<(), JsValue> {
    let window = web_sys::window().ok_or("no window")?;
    let document = window.document().ok_or("no document")?;
    let canvas = app.borrow().canvas.clone();

    let on = |target: &web_sys::EventTarget, event: &str, handler: Box<dyn FnMut(web_sys::Event)>| {
        let closure = Closure::wrap(handler);
        let result = target.add_event_listener_with_callback(event, closure.as_ref().unchecked_ref());
        closure.forget();
        result
    };
    let captured = {
        let (document, canvas) = (document.clone(), canvas.clone());
        move || document.pointer_lock_element().is_some_and(|e| e == **canvas)
    };

    {
        let receiver = app.clone();
        let handler = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            receiver.borrow_mut().on_worker_message(event.data());
        });
        app.borrow().worker.set_onmessage(Some(handler.as_ref().unchecked_ref()));
        handler.forget();
    }
    {
        let (app, captured) = (app.clone(), captured.clone());
        on(
            &window,
            "keydown",
            Box::new(move |event| {
                let event: KeyboardEvent = event.unchecked_into();
                // Leave keys alone while the player types in the page.
                if !captured()
                    && event.target().is_some_and(|t| t.dyn_ref::<web_sys::HtmlElement>().is_some_and(is_text_input))
                {
                    return;
                }
                let code = event.code();
                let mut app = app.borrow_mut();
                if let Some(digit) = code.strip_prefix("Digit").and_then(|d| d.parse::<isize>().ok()) {
                    app.select(digit - 1);
                }
                if captured() {
                    event.prevent_default();
                }
                app.keys.insert(code);
            }),
        )?;
    }
    {
        let app = app.clone();
        on(
            &window,
            "keyup",
            Box::new(move |event| {
                app.borrow_mut().keys.remove(&event.unchecked_into::<KeyboardEvent>().code());
            }),
        )?;
    }
    {
        // Keys released while the window is in the background never report it.
        let app = app.clone();
        on(&window, "blur", Box::new(move |_| app.borrow_mut().keys.clear()))?;
    }
    {
        let (app, captured) = (app.clone(), captured.clone());
        on(
            &document,
            "mousemove",
            Box::new(move |event| {
                if captured() {
                    let event: MouseEvent = event.unchecked_into();
                    app.borrow_mut().look(event.movement_x() as f32, event.movement_y() as f32);
                }
            }),
        )?;
    }
    {
        let (app, captured, element) = (app.clone(), captured.clone(), canvas.clone());
        on(
            &canvas,
            "mousedown",
            Box::new(move |event| {
                let event: MouseEvent = event.unchecked_into();
                if !captured() {
                    element.request_pointer_lock();
                } else if event.button() == 0 || event.button() == 2 {
                    app.borrow_mut().interact(event.button() == 2);
                }
            }),
        )?;
    }
    on(&canvas, "contextmenu", Box::new(|event| event.prevent_default()))?;
    {
        let (app, captured) = (app.clone(), captured.clone());
        on(
            &canvas,
            "wheel",
            Box::new(move |event| {
                if captured() {
                    let delta = event.unchecked_into::<WheelEvent>().delta_y();
                    let mut app = app.borrow_mut();
                    let slot = app.selected as isize + if delta > 0.0 { 1 } else { -1 };
                    app.select(slot);
                }
            }),
        )?;
    }

    // The frame loop: a closure that reschedules itself.
    let tick: Rc<RefCell<Option<Closure<dyn FnMut(f64)>>>> = Rc::new(RefCell::new(None));
    let again = tick.clone();
    let app = app.clone();
    let schedule = move |callback: &Closure<dyn FnMut(f64)>| {
        if let Some(window) = web_sys::window() {
            let _ = window.request_animation_frame(callback.as_ref().unchecked_ref());
        }
    };
    *tick.borrow_mut() = Some(Closure::new(move |time: f64| {
        app.borrow_mut().frame(time);
        schedule(again.borrow().as_ref().expect("set below"));
    }));
    schedule(tick.borrow().as_ref().expect("just set"));
    Ok(())
}

fn is_text_input(element: &web_sys::HtmlElement) -> bool {
    matches!(element.tag_name().as_str(), "INPUT" | "TEXTAREA") || element.is_content_editable()
}
