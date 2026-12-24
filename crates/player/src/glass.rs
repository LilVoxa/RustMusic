//! Liquid glass for egui: floating surfaces that bend and blur what is under them.
//!
//! egui paints a whole frame in one pass, so nothing it draws can see what is below. This
//! plugin takes the finished frame over ([`egui::Plugin::output_hook`]) and draws it in steps:
//!
//! 1. the page (everything painted before the first glass) goes to a texture;
//! 2. [`liquid_rust`] draws the glass of the bars over it into a second texture;
//! 3. while a menu or a dialog is open, the text of the bars is drawn on top and the glass of
//!    the popups is made from that, in a third texture;
//! 4. the window shows the last texture, with the rest of the frame drawn straight over it.
//!
//! A step is skipped while nothing it depends on has changed: a clock that ticks on the player
//! draws neither the page nor the glass again.
//!
//! The application calls [`surface`] (or [`shape`]) where it would paint the ground of a
//! floating panel. Without this plugin (the tests, no graphics card), while the glass is being
//! prepared at the start, and with "Reduce transparency" on, the same call gives a solid panel.
//!
//! This is the only file that knows [`liquid_rust`].

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use eframe::egui::epaint::textures::TexturesDelta;
use eframe::egui::epaint::{
    self, ClippedPrimitive, ClippedShape, Mesh, PaintCallback, RectShape, TextureId,
};
use eframe::egui::{
    self, Color32, Context, CornerRadius, FullOutput, Id, Painter, Rect, Shape, Stroke, StrokeKind,
    pos2,
};
use eframe::egui_wgpu::{self, ScreenDescriptor};
use eframe::wgpu;
use liquid_rust::{Appearance, GlassId, Material, Scene, Shadow, Tone};

use crate::theme::Palette;

/// What a surface is for, which decides how thick its glass is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The player and the bar at the top: thin, the page shows through the most.
    Bar,
    /// The sidebar and the queue.
    Panel,
    /// Menus, dialogs and notices, above the bars: thick.
    Popup,
}

impl Kind {
    fn level(self) -> usize {
        match self {
            Self::Bar | Self::Panel => 0,
            Self::Popup => 1,
        }
    }

    /// The glass of this kind of surface. The two tones hold the brightness of the face within
    /// limits whatever is behind it, so that text stays readable (see the tests).
    fn material(self) -> Material {
        let (frost, dark, light) = match self {
            Self::Bar => (
                9.0,
                tone(0.03, 0.6, 0.42, 0.0, 0.7),
                tone(0.0, 0.96, 0.45, 0.57, 0.0),
            ),
            Self::Panel => (
                16.0,
                tone(0.03, 0.6, 0.6, 0.0, 0.7),
                tone(0.0, 0.96, 0.5, 0.6, 0.0),
            ),
            Self::Popup => (
                22.0,
                tone(0.05, 0.7, 0.78, 0.0, 0.76),
                tone(0.0, 0.97, 0.6, 0.74, 0.0),
            ),
        };
        Material {
            refraction: 0.75,
            depth: match self {
                Self::Bar => 22.0,
                Self::Panel | Self::Popup => 26.0,
            },
            dispersion: 0.18,
            frost,
            splay: 0.25,
            specular: 0.42,
            rim: 0.12,
            rim_shade: 0.04,
            hairline: 0.05,
            edge: 0.12,
            shadow: Shadow {
                offset_y: 8.0,
                blur: 26.0,
                opacity: 0.22,
            },
            light_tone: light,
            dark_tone: dark,
            adaptive: false,
            tint: None,
            dim: 0.0,
        }
    }
}

const fn tone(lift: f32, luminance: f32, mix: f32, lighten: f32, darken: f32) -> Tone {
    Tone {
        lift,
        luminance,
        luminance_mix: mix,
        lighten,
        darken_to: 0.0,
        darken,
    }
}

/// A place in the frame where a glass surface goes; what is painted after it lies on top.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Marker {
    id: Id,
    rect: Rect,
    radius: f32,
    kind: Kind,
    fill: Color32,
    line: Color32,
    shadow: Color32,
    dark: bool,
}

impl Marker {
    /// The same surface without glass.
    fn solid(&self) -> Shape {
        // A corner radius is at most half of the shorter side; `as` saturates.
        let radius = CornerRadius::same(self.radius.min(self.rect.size().min_elem() / 2.0) as u8);
        let shadow = egui::Shadow {
            offset: [0, 8],
            blur: 28,
            spread: 0,
            color: self.shadow,
        };
        Shape::Vec(vec![
            shadow.as_shape(self.rect, radius).into(),
            RectShape::new(
                self.rect,
                radius,
                self.fill,
                Stroke::new(1.0, self.line),
                StrokeKind::Inside,
            )
            .into(),
        ])
    }
}

/// The ground of a floating surface as a shape, for a place reserved with `painter.add`.
pub fn shape(
    ctx: &Context,
    id: Id,
    rect: Rect,
    radius: f32,
    kind: Kind,
    palette: &Palette,
) -> Shape {
    let marker = Marker {
        id,
        rect,
        radius,
        kind,
        fill: match kind {
            Kind::Bar => palette.pill,
            Kind::Panel => palette.surface,
            Kind::Popup => palette.raised,
        },
        line: palette.separator,
        shadow: palette.shadow,
        dark: palette.text.r() > palette.background.r(),
    };
    if ctx.plugin_opt::<Glass>().is_some() {
        Shape::Callback(PaintCallback {
            rect,
            callback: Arc::new(marker),
        })
    } else {
        marker.solid()
    }
}

/// Paints the ground of a floating surface: glass, or a solid panel where there is none.
pub fn surface(painter: &Painter, id: Id, rect: Rect, radius: f32, kind: Kind, palette: &Palette) {
    painter.add(shape(painter.ctx(), id, rect, radius, kind, palette));
}

/// Turns the glass on or off ("Reduce transparency"); off, its memory is given back.
pub fn set_enabled(ctx: &Context, enabled: bool) {
    if let Some(engine) = engine_of(ctx) {
        let mut engine = lock(&engine);
        if engine.enabled != enabled {
            engine.enabled = enabled;
            if !enabled {
                engine.release();
            }
            drop(engine);
            ctx.request_repaint();
        }
    }
}

/// Gives back the memory of the pictures behind the glass, for a window that nobody sees. The
/// next frame makes them again.
pub fn release(ctx: &Context) {
    if let Some(engine) = engine_of(ctx) {
        let delta = ctx.tex_manager().write().take_delta();
        let mut engine = lock(&engine);
        engine.textures.append(delta);
        engine.apply_textures();
        engine.free_unused();
        engine.release();
        // Nothing more is drawn for now, which is when wgpu would otherwise free all this.
        for _ in 0..2 {
            if let Err(error) = engine.device.poll(wgpu::PollType::wait_indefinitely()) {
                log::warn!("cannot give back the memory of the graphics card: {error}");
            }
        }
    }
}

fn engine_of(ctx: &Context) -> Option<Arc<Mutex<Engine>>> {
    ctx.plugin_opt::<Glass>()
        .map(|glass| Arc::clone(&glass.lock().engine))
}

fn lock(engine: &Mutex<Engine>) -> MutexGuard<'_, Engine> {
    engine.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The egui plugin.
pub struct Glass {
    engine: Arc<Mutex<Engine>>,
}

impl Glass {
    /// The plugin for a window drawn with `state`, or `None` when its graphics driver cannot do
    /// it. The glass is prepared on a thread of its own, which takes a second or two the first
    /// time on Windows.
    pub fn new(ctx: &Context, state: &egui_wgpu::RenderState) -> Option<Self> {
        let format = state.target_format;
        let flags = state.adapter.get_downlevel_capabilities().flags;
        let usable = format.is_srgb() || flags.contains(wgpu::DownlevelFlags::VIEW_FORMATS);
        let eight_bits = matches!(
            format.remove_srgb_suffix(),
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm
        );
        if !usable || !eight_bits {
            log::info!("no liquid glass with this graphics driver ({format:?})");
            return None;
        }
        let engine = Arc::new(Mutex::new(Engine::new(state)));
        let (device, engine_later, ctx) =
            (state.device.clone(), Arc::downgrade(&engine), ctx.clone());
        let prepare = move || {
            let renderer = liquid_rust::Renderer::new(&device, format.add_srgb_suffix());
            if let Some(engine) = engine_later.upgrade() {
                lock(&engine).liquid = Some(renderer);
                ctx.request_repaint();
            }
        };
        if let Err(error) = std::thread::Builder::new()
            .name("glass".to_owned())
            .spawn(prepare)
        {
            log::warn!("cannot prepare the liquid glass: {error}");
        }
        Some(Self { engine })
    }
}

/// Installs the glass in the window being opened, when its graphics driver can do it.
pub fn install(cc: &eframe::CreationContext<'_>) {
    if let Some(glass) = cc
        .wgpu_render_state
        .as_ref()
        .and_then(|state| Glass::new(&cc.egui_ctx, state))
    {
        cc.egui_ctx.add_plugin(glass);
    }
}

impl egui::Plugin for Glass {
    fn debug_name(&self) -> &'static str {
        "liquid glass"
    }

    fn output_hook(&mut self, ctx: &Context, output: &mut FullOutput) {
        let mut engine = lock(&self.engine);
        engine
            .textures
            .append(std::mem::take(&mut output.textures_delta));
        let shapes = std::mem::take(&mut output.shapes);
        engine.take_frame(ctx, shapes, output.pixels_per_point);
        drop(engine);
        let rect = ctx.viewport_rect();
        let window = Window(Arc::clone(&self.engine));
        let shape = egui_wgpu::Callback::new_paint_callback(rect, window);
        output.shapes.push(ClippedShape {
            clip_rect: rect,
            shape: Shape::Callback(shape),
            transform_after_tessellation: Default::default(),
        });
    }
}

/// What eframe's own renderer draws: the frame this plugin took over.
struct Window(Arc<Mutex<Engine>>);

impl egui_wgpu::CallbackTrait for Window {
    fn prepare(
        &self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        screen: &ScreenDescriptor,
        _encoder: &mut wgpu::CommandEncoder,
        _resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        lock(&self.0).draw(screen);
        Vec::new()
    }

    fn paint(
        &self,
        info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _resources: &egui_wgpu::CallbackResources,
    ) {
        let engine = lock(&self.0);
        let screen = ScreenDescriptor {
            size_in_pixels: info.screen_size_px,
            pixels_per_point: info.pixels_per_point,
        };
        engine.egui.render(pass, &engine.top, &screen);
    }
}

/// A texture the size of the window, drawn into by egui (which works in gamma space) and by the
/// glass (which works in linear light), and shown as a picture.
struct Picture {
    gamma: wgpu::TextureView,
    linear: wgpu::TextureView,
    id: TextureId,
}

/// The glass surfaces of one level.
#[derive(Default)]
struct Level {
    scene: Scene,
    surfaces: HashMap<Id, (GlassId, Marker)>,
    markers: Vec<Marker>,
    /// The glass has to be drawn again although nothing behind it changed.
    changed: bool,
}

impl Level {
    /// Brings the scene up to the surfaces of this frame.
    fn sync(&mut self) {
        if let Some(first) = self.markers.first() {
            let appearance = Appearance {
                dark: first.dark,
                adapt_to_content: false,
                ..Appearance::default()
            };
            if self.scene.appearance != appearance {
                self.scene.appearance = appearance;
                self.changed = true;
            }
        }
        // egui moves the surfaces; the crate's own springs would lag behind their text.
        self.scene.physics = false;
        self.scene.glass_on_glass = false;
        let seen: HashSet<Id> = self.markers.iter().map(|marker| marker.id).collect();
        let scene = &mut self.scene;
        let before = self.surfaces.len();
        self.surfaces.retain(|id, (glass, _)| {
            let keep = seen.contains(id);
            if !keep {
                scene.remove(*glass);
            }
            keep
        });
        self.changed |= self.surfaces.len() != before;
        for marker in &self.markers {
            let frame = liquid_rust::Rect {
                x: marker.rect.min.x,
                y: marker.rect.min.y,
                width: marker.rect.width(),
                height: marker.rect.height(),
            };
            let corner = liquid_rust::Shape::Rounded(marker.radius);
            match self.surfaces.get_mut(&marker.id) {
                Some((_, shown)) if shown == marker => continue,
                Some((glass, shown)) => {
                    scene.place(*glass, frame);
                    scene.set_shape(*glass, corner);
                    if shown.kind != marker.kind {
                        scene.set_material(*glass, marker.kind.material());
                    }
                    *shown = *marker;
                }
                None => {
                    let glass = liquid_rust::Glass::new(frame)
                        .shape(corner)
                        .material(marker.kind.material());
                    let glass = scene.add(glass);
                    self.surfaces.insert(marker.id, (glass, *marker));
                }
            }
            self.changed = true;
        }
        scene.update(0.0);
    }
}

/// How much of the glass is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Amount {
    #[default]
    Everything,
    /// Not the panes at the sides, by far the largest.
    Bars,
    Nothing,
}

/// Draws less glass where the graphics card does not keep up with it. It only ever goes down:
/// a window that changes its looks back and forth would be worse than a plain one.
#[derive(Debug, Default)]
struct Pace {
    amount: Amount,
    times: Vec<f32>,
}

impl Pace {
    /// The longest the glass may take, in milliseconds: a quarter of a frame at 60 a second.
    const LIMIT: f32 = 4.0;
    /// How many frames are looked at together, so that a single slow one changes nothing.
    const FRAMES: usize = 24;

    fn limit() -> f32 {
        #[cfg(feature = "measure-hooks")]
        if let Some(limit) = std::env::var("GLASS_LIMIT")
            .ok()
            .and_then(|text| text.parse().ok())
        {
            return limit;
        }
        Self::LIMIT
    }

    /// Notes how many milliseconds the glass of a frame took.
    fn measured(&mut self, time: f32) {
        self.times.push(time);
        if self.times.len() < Self::FRAMES {
            return;
        }
        self.times.sort_by(f32::total_cmp);
        let middle = self.times.get(Self::FRAMES / 2).copied().unwrap_or(0.0);
        self.times.clear();
        if middle <= Self::limit() || self.amount == Amount::Nothing {
            return;
        }
        self.amount = match self.amount {
            Amount::Everything => Amount::Bars,
            Amount::Bars | Amount::Nothing => Amount::Nothing,
        };
        log::info!(
            "the glass takes {middle:.1} ms a frame: down to {:?}",
            self.amount
        );
    }
}

struct Engine {
    device: wgpu::Device,
    queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    /// Draws everything egui made. It holds the only copy of the textures: eframe's own
    /// renderer gets none.
    egui: egui_wgpu::Renderer,
    /// `None` until it is prepared.
    liquid: Option<liquid_rust::Renderer>,
    enabled: bool,

    /// Texture changes not yet applied.
    textures: TexturesDelta,
    /// Textures the frame on screen may still use, freed with the next one.
    unused: HashSet<TextureId>,

    size: [u32; 2],
    page: Option<Picture>,
    /// The page with the glass of a level over it.
    levels: [(Level, Option<Picture>); 2],
    /// What is under the glass, as shapes to notice a change and as triangles to draw.
    page_shapes: Vec<ClippedShape>,
    page_jobs: Vec<ClippedPrimitive>,
    page_changed: bool,
    /// What lies on the bars, kept only while a popup is above them.
    bar_shapes: Vec<ClippedShape>,
    bar_jobs: Vec<ClippedPrimitive>,
    bars_changed: bool,
    /// The picture of the bars has their text in it.
    bars_baked: bool,
    /// Which level the blur kept by `liquid` belongs to.
    blurred: Option<usize>,
    /// What is drawn straight into the window.
    top: Vec<ClippedPrimitive>,
    pixels_per_point: f32,
    timer: timing::Timer,
    pace: Pace,
}

impl Engine {
    fn new(state: &egui_wgpu::RenderState) -> Self {
        Self {
            device: state.device.clone(),
            queue: state.queue.clone(),
            format: state.target_format,
            egui: egui_wgpu::Renderer::new(
                &state.device,
                state.target_format,
                egui_wgpu::RendererOptions::default(),
            ),
            liquid: None,
            enabled: true,
            textures: TexturesDelta::default(),
            unused: HashSet::new(),
            size: [0, 0],
            page: None,
            levels: Default::default(),
            page_shapes: Vec::new(),
            page_jobs: Vec::new(),
            page_changed: true,
            bar_shapes: Vec::new(),
            bar_jobs: Vec::new(),
            bars_changed: true,
            bars_baked: false,
            blurred: None,
            top: Vec::new(),
            pixels_per_point: 1.0,
            timer: timing::Timer::new(&state.device, &state.queue),
            pace: Pace::default(),
        }
    }

    /// Sorts the shapes of a finished frame into what is under the glass, on the bars and on
    /// the popups, and turns what changed into triangles.
    fn take_frame(&mut self, ctx: &Context, shapes: Vec<ClippedShape>, pixels_per_point: f32) {
        for (level, _) in &mut self.levels {
            level.markers.clear();
        }
        for time in self.timer.take() {
            self.pace.measured(time);
        }
        let glass = self.enabled && self.liquid.is_some();
        let mut parts: [Vec<ClippedShape>; 3] = Default::default();
        let mut above = 0;
        for shape in shapes {
            let marker = match &shape.shape {
                Shape::Callback(callback) => callback.callback.downcast_ref::<Marker>().copied(),
                _ => None,
            };
            let shape = match marker {
                None => shape,
                Some(marker) => {
                    // A menu that opens grows into place; its glass grows with it.
                    let moved = shape.transform_after_tessellation;
                    let marker = Marker {
                        rect: moved * marker.rect,
                        radius: marker.radius * moved.scaling,
                        ..marker
                    };
                    if glass && self.accepts(&marker, above) {
                        above = marker.kind.level() + 1;
                        if let Some((level, _)) = self.levels.get_mut(marker.kind.level()) {
                            level.markers.push(marker);
                        }
                        continue;
                    }
                    ClippedShape {
                        shape: marker.solid(),
                        transform_after_tessellation: Default::default(),
                        ..shape
                    }
                }
            };
            if let Some(part) = parts.get_mut(above) {
                part.push(shape);
            }
        }
        let [page, bars, popups] = parts;
        let scaled = (self.pixels_per_point - pixels_per_point).abs() > f32::EPSILON;
        self.pixels_per_point = pixels_per_point;
        let whole = self.textures.set.iter().any(|(id, deltas)| {
            // New letters are added to the font texture without moving the others.
            self.egui.texture(id).is_some()
                && (*id != TextureId::default() || deltas.iter().any(|delta| delta.pos.is_none()))
        });
        self.top.clear();
        let shown = match above {
            // No glass in this frame: everything goes straight to the window.
            0 => {
                self.forget_pictures();
                self.top = ctx.tessellate(page, pixels_per_point);
                return;
            }
            1 => {
                if let Some(picture) = self.levels[1].1.take() {
                    self.egui.free_texture(&picture.id);
                }
                self.bar_shapes = Vec::new();
                self.bar_jobs = Vec::new();
                self.bars_changed = true;
                bars
            }
            _ => {
                if scaled || whole || self.bar_shapes != bars {
                    self.bar_jobs = ctx.tessellate(bars.clone(), pixels_per_point);
                    self.bar_shapes = bars;
                    self.bars_changed = true;
                }
                popups
            }
        };
        if scaled || whole || self.page_shapes != page {
            self.page_jobs = ctx.tessellate(page.clone(), pixels_per_point);
            self.page_shapes = page;
            self.page_changed = true;
        }
        for (level, _) in &mut self.levels {
            level.sync();
        }
        self.top = ctx.tessellate(shown, pixels_per_point);
    }

    /// Whether a surface can be glass. A popup over another popup is solid, because its glass
    /// would be under the text of the first one; and so is what the graphics card is too slow
    /// for.
    fn accepts(&self, marker: &Marker, above: usize) -> bool {
        let level = marker.kind.level();
        let kept_up_with = match self.pace.amount {
            Amount::Everything => true,
            Amount::Bars => marker.kind != Kind::Panel,
            Amount::Nothing => false,
        };
        if !kept_up_with || level + 1 < above {
            return false;
        }
        let same_level = self.levels.get(level).map(|(level, _)| &level.markers);
        level == 0
            || same_level.is_some_and(|others| {
                others
                    .iter()
                    .all(|other| !other.rect.intersects(marker.rect))
            })
    }

    /// Applies the texture changes of the frames since the last one drawn.
    fn apply_textures(&mut self) {
        self.free_unused();
        for (id, deltas) in self.textures.set.drain() {
            for delta in deltas {
                if delta.pos.is_none() || self.egui.texture(&id).is_some() {
                    self.egui
                        .update_texture(&self.device, &self.queue, id, &delta);
                }
            }
        }
        self.unused.extend(self.textures.free.drain());
    }

    fn free_unused(&mut self) {
        for id in self.unused.drain() {
            self.egui.free_texture(&id);
        }
    }

    fn forget_pictures(&mut self) {
        let popup = self.levels[1].1.take();
        for picture in [self.page.take(), self.levels[0].1.take(), popup]
            .into_iter()
            .flatten()
        {
            self.egui.free_texture(&picture.id);
        }
        self.page_shapes = Vec::new();
        self.page_jobs = Vec::new();
        self.bar_shapes = Vec::new();
        self.bar_jobs = Vec::new();
        self.page_changed = true;
        self.bars_changed = true;
        self.blurred = None;
    }

    /// Frees the pictures and shrinks the blur kept by the glass renderer.
    fn release(&mut self) {
        self.forget_pictures();
        self.top = Vec::new();
        let small = [2, 2];
        let (from, to) = (self.picture(small), self.picture(small));
        if let Some(liquid) = &mut self.liquid {
            let mut encoder = self.device.create_command_encoder(&Default::default());
            liquid.render(
                &self.device,
                &self.queue,
                &mut encoder,
                &liquid_rust::Frame {
                    content: &from.linear,
                    target: &to.linear,
                    size: (2, 2),
                    scale: 1.0,
                    content_changed: true,
                },
                &Scene::new(),
            );
            self.queue.submit([encoder.finish()]);
        }
        self.egui.free_texture(&from.id);
        self.egui.free_texture(&to.id);
    }

    fn picture(&mut self, [width, height]: [u32; 2]) -> Picture {
        let linear = self.format.add_srgb_suffix();
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("behind the glass"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[linear],
        });
        let gamma = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let linear = texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(linear),
            ..Default::default()
        });
        let id = self
            .egui
            .register_native_texture(&self.device, &gamma, wgpu::FilterMode::Nearest);
        Picture { gamma, linear, id }
    }

    /// Draws triangles into a picture, over `clear` or over what is there.
    fn paint_jobs(
        egui: &mut egui_wgpu::Renderer,
        (device, queue): (&wgpu::Device, &wgpu::Queue),
        encoder: &mut wgpu::CommandEncoder,
        jobs: &[ClippedPrimitive],
        screen: &ScreenDescriptor,
        view: &wgpu::TextureView,
        clear: bool,
    ) {
        egui.update_buffers(device, queue, encoder, jobs, screen);
        let load = if clear {
            wgpu::LoadOp::Clear(wgpu::Color::BLACK)
        } else {
            wgpu::LoadOp::Load
        };
        let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("under the glass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            ..Default::default()
        });
        egui.render(&mut pass.forget_lifetime(), jobs, screen);
    }

    /// Draws the page and the glass that changed, and uploads what goes straight to the window.
    fn draw(&mut self, screen: &ScreenDescriptor) {
        self.apply_textures();
        let size = screen.size_in_pixels;
        let bars = !self.levels[0].0.markers.is_empty();
        let popups = !self.levels[1].0.markers.is_empty();
        if (bars || popups) && size.iter().all(|side| *side > 0) {
            if self.size != size {
                let jobs = std::mem::take(&mut self.page_jobs);
                let shapes = std::mem::take(&mut self.page_shapes);
                let bar_jobs = std::mem::take(&mut self.bar_jobs);
                let bar_shapes = std::mem::take(&mut self.bar_shapes);
                self.forget_pictures();
                (self.page_jobs, self.page_shapes) = (jobs, shapes);
                (self.bar_jobs, self.bar_shapes) = (bar_jobs, bar_shapes);
                self.size = size;
            }
            self.draw_glass(screen, popups);
        }
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.egui
            .update_buffers(&self.device, &self.queue, &mut encoder, &self.top, screen);
    }

    fn draw_glass(&mut self, screen: &ScreenDescriptor, popups: bool) {
        let size = screen.size_in_pixels;
        if self.page.is_none() {
            self.page = Some(self.picture(size));
            self.page_changed = true;
        }
        for index in 0..=usize::from(popups) {
            if self
                .levels
                .get(index)
                .is_some_and(|level| level.1.is_none())
            {
                let picture = self.picture(size);
                if let Some((level, slot)) = self.levels.get_mut(index) {
                    level.changed = true;
                    *slot = Some(picture);
                }
            }
        }
        let gpu = (&self.device, &self.queue);
        let [(bar_level, bar_picture), (popup_level, popup_picture)] = &mut self.levels;
        let (Some(liquid), Some(page), Some(bar_picture)) =
            (&mut self.liquid, &self.page, &*bar_picture)
        else {
            return;
        };
        let mut frame = |encoder: &mut wgpu::CommandEncoder,
                         (index, level): (usize, &mut Level),
                         (content, target): (&Picture, &Picture),
                         changed: bool| {
            liquid.render(
                gpu.0,
                gpu.1,
                encoder,
                &liquid_rust::Frame {
                    content: &content.linear,
                    target: &target.linear,
                    size: (size[0], size[1]),
                    scale: screen.pixels_per_point,
                    // The blur is kept for one level at a time.
                    content_changed: changed || self.blurred != Some(index),
                },
                &level.scene,
            );
            self.blurred = Some(index);
            level.changed = false;
        };

        // The page and the glass of the bars.
        let page_drawn = std::mem::take(&mut self.page_changed);
        let bars_drawn = page_drawn
            || bar_level.changed
            || self.bars_baked != popups
            || (popups && self.bars_changed);
        if bars_drawn {
            let mut encoder = gpu.0.create_command_encoder(&Default::default());
            self.timer.mark(&mut encoder, 0);
            if page_drawn {
                let (jobs, view) = (&self.page_jobs, &page.gamma);
                Self::paint_jobs(&mut self.egui, gpu, &mut encoder, jobs, screen, view, true);
            }
            self.timer.mark(&mut encoder, 1);
            frame(
                &mut encoder,
                (0, bar_level),
                (page, bar_picture),
                page_drawn,
            );
            self.timer.finish(&mut encoder);
            // Sent now: the next step writes other data into the same buffers.
            gpu.1.submit([encoder.finish()]);
            self.timer.read();
        }
        self.bars_baked = popups;

        // The text of the bars and the glass of the popups.
        let mut shown = bar_picture;
        if let (true, Some(popup_picture)) = (popups, &*popup_picture) {
            shown = popup_picture;
            if bars_drawn || popup_level.changed {
                let mut encoder = gpu.0.create_command_encoder(&Default::default());
                if bars_drawn {
                    let (jobs, view) = (&self.bar_jobs, &bar_picture.gamma);
                    Self::paint_jobs(&mut self.egui, gpu, &mut encoder, jobs, screen, view, false);
                }
                frame(
                    &mut encoder,
                    (1, popup_level),
                    (bar_picture, popup_picture),
                    bars_drawn,
                );
                gpu.1.submit([encoder.finish()]);
            }
            self.bars_changed = false;
        }

        // The window shows the result under the rest of the frame.
        let points = |pixels: u32| pixels as f32 / screen.pixels_per_point;
        let window = Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(points(size[0]), points(size[1])),
        );
        let mut mesh = Mesh::with_texture(shown.id);
        mesh.add_rect_with_uv(
            window,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        self.top.insert(
            0,
            ClippedPrimitive {
                clip_rect: window,
                primitive: epaint::Primitive::Mesh(mesh),
            },
        );
    }
}

/// How long the graphics card takes for the page and for the glass, by its own clock (where it
/// has one that can be read).
pub mod timing {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use eframe::wgpu;

    /// Milliseconds of the page and of the glass, one pair for each frame measured, for
    /// `examples/measure.rs`.
    #[cfg(feature = "measure-hooks")]
    static TIMES: Mutex<Vec<(f32, f32)>> = Mutex::new(Vec::new());

    /// Frames further apart than this do not count: a graphics card with little to do slows its
    /// clock down.
    const BUSY: Duration = Duration::from_millis(60);

    /// The features the device must have.
    pub const FEATURES: wgpu::Features =
        wgpu::Features::TIMESTAMP_QUERY.union(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS);

    /// The times since the last call.
    #[cfg(feature = "measure-hooks")]
    pub fn take() -> Vec<(f32, f32)> {
        std::mem::take(&mut TIMES.lock().unwrap_or_else(PoisonError::into_inner))
    }

    struct Parts {
        queries: wgpu::QuerySet,
        resolved: wgpu::Buffer,
        read: wgpu::Buffer,
        nanoseconds: f32,
    }

    pub(super) struct Timer {
        parts: Option<Parts>,
        busy: Arc<AtomicBool>,
        /// Milliseconds of the glass in the frames not yet taken.
        times: Arc<Mutex<Vec<f32>>>,
        last: Option<Instant>,
    }

    impl Timer {
        pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
            let buffer = |usage| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("glass times"),
                    size: 24,
                    usage: usage | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            };
            Self {
                parts: device.features().contains(FEATURES).then(|| Parts {
                    queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                        label: Some("glass times"),
                        ty: wgpu::QueryType::Timestamp,
                        count: 3,
                    }),
                    resolved: buffer(
                        wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                    ),
                    read: buffer(wgpu::BufferUsages::MAP_READ),
                    nanoseconds: queue.get_timestamp_period(),
                }),
                busy: Arc::new(AtomicBool::new(false)),
                times: Arc::default(),
                last: None,
            }
        }

        /// The times of the glass since the last call, of frames that came one after another.
        pub(super) fn take(&self) -> Vec<f32> {
            std::mem::take(&mut self.times.lock().unwrap_or_else(PoisonError::into_inner))
        }

        /// The parts, unless the times of an earlier frame are still on their way.
        fn ready(&self) -> Option<&Parts> {
            let busy = self.busy.load(Ordering::Acquire);
            self.parts.as_ref().filter(|_| !busy)
        }

        pub(super) fn mark(&self, encoder: &mut wgpu::CommandEncoder, index: u32) {
            if let Some(parts) = self.ready() {
                encoder.write_timestamp(&parts.queries, index);
            }
        }

        pub(super) fn finish(&self, encoder: &mut wgpu::CommandEncoder) {
            self.mark(encoder, 2);
            if let Some(parts) = self.ready() {
                encoder.resolve_query_set(&parts.queries, 0..3, &parts.resolved, 0);
                encoder.copy_buffer_to_buffer(&parts.resolved, 0, &parts.read, 0, 24);
            }
        }

        /// Asks for the times of the frame just sent.
        pub(super) fn read(&mut self) {
            let last = self.last.replace(Instant::now());
            let counts = last.is_some_and(|last| last.elapsed() < BUSY);
            let Some(parts) = self.ready() else { return };
            self.busy.store(true, Ordering::Release);
            let (buffer, busy) = (parts.read.clone(), Arc::clone(&self.busy));
            let times = Arc::clone(&self.times);
            let milliseconds = parts.nanoseconds / 1.0e6;
            parts
                .read
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    if result.is_ok() {
                        if let Ok(data) = buffer.slice(..).get_mapped_range() {
                            let ticks: Vec<u64> = data
                                .as_chunks()
                                .0
                                .iter()
                                .map(|bytes| u64::from_le_bytes(*bytes))
                                .collect();
                            if let [start, page, end] = ticks[..] {
                                let time =
                                    |a: u64, b: u64| b.saturating_sub(a) as f32 * milliseconds;
                                #[cfg(feature = "measure-hooks")]
                                TIMES
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .push((time(start, page), time(page, end)));
                                if counts && start <= page {
                                    times
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner)
                                        .push(time(page, end));
                                }
                            }
                        }
                        buffer.unmap();
                    }
                    busy.store(false, Ordering::Release);
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::tests::contrast;

    /// The colour of the glass over `behind`, as `tone()` in the shader of `liquid_rust` works
    /// it out (values in gamma space, 0 to 1).
    fn face(behind: [f32; 3], tone: &Tone) -> Color32 {
        let brightness = |c: [f32; 3]| 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
        let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
        let lifted = behind.map(|v| (v + tone.lift).min(1.0));
        let shift = tone.luminance - brightness(lifted);
        let mut even = lifted.map(|v| v + shift);
        let (middle, low, high) = (
            brightness(even),
            even[0].min(even[1]).min(even[2]),
            even[0].max(even[1]).max(even[2]),
        );
        if low < 0.0 {
            even = even.map(|v| middle + (v - middle) * middle / (middle - low).max(1e-5));
        }
        if high > 1.0 {
            even = even.map(|v| middle + (v - middle) * (1.0 - middle) / (high - middle).max(1e-5));
        }
        let [r, g, b] = [0, 1, 2].map(|i| {
            let v = mix(lifted[i], even[i], tone.luminance_mix);
            let v = mix(v, 1.0, tone.lighten);
            (mix(v, v.min(tone.darken_to), tone.darken) * 255.0).round() as u8
        });
        Color32::from_rgb(r, g, b)
    }

    /// Every mix of five strengths of red, green and blue: what a cover can put behind.
    fn anything_behind() -> impl Iterator<Item = [f32; 3]> {
        let steps = [0.0, 0.25, 0.5, 0.75, 1.0];
        (0..125).map(move |n| [steps[n / 25], steps[n / 5 % 5], steps[n % 5]])
    }

    #[test]
    fn text_on_glass_is_readable_over_anything() {
        for kind in [Kind::Bar, Kind::Panel, Kind::Popup] {
            let material = kind.material();
            for (palette, tone) in [
                (Palette::DARK, material.dark_tone),
                (Palette::LIGHT, material.light_tone),
            ] {
                for behind in anything_behind() {
                    let ground = face(behind, &tone);
                    let least = |colour, limit| {
                        let shown = contrast(colour, ground);
                        assert!(shown >= limit, "{kind:?} over {behind:?}: {shown}");
                    };
                    least(palette.text, 7.0);
                    least(palette.weak_text, 4.5);
                    least(palette.warning, 4.5);
                    // Accent marks (icons, a mode that is on); accent text only in popups.
                    let popup = kind == Kind::Popup;
                    least(palette.accent_text, if popup { 4.5 } else { 3.0 });
                }
            }
        }
    }

    #[test]
    fn a_slow_graphics_card_gets_less_glass_and_a_single_slow_frame_changes_nothing() {
        let mut pace = Pace::default();
        let mut frames = |time: f32, count: usize| {
            (0..count).for_each(|_| pace.measured(time));
            pace.amount
        };
        assert_eq!(frames(0.2, 4 * Pace::FRAMES), Amount::Everything);
        assert_eq!(frames(50.0, 3), Amount::Everything);
        assert_eq!(frames(0.2, Pace::FRAMES - 3), Amount::Everything);
        assert_eq!(frames(9.0, Pace::FRAMES), Amount::Bars);
        let enough = frames(3.0, 4 * Pace::FRAMES);
        assert_eq!(enough, Amount::Bars, "fast enough now, and it stays");
        assert_eq!(frames(9.0, Pace::FRAMES), Amount::Nothing);
    }

    #[test]
    fn without_the_plugin_a_surface_is_a_solid_panel() {
        let ctx = Context::default();
        let rect = Rect::from_min_size(pos2(10.0, 10.0), egui::vec2(200.0, 56.0));
        let id = Id::unique("test");
        for (kind, fill) in [
            (Kind::Bar, Palette::DARK.pill),
            (Kind::Panel, Palette::DARK.surface),
            (Kind::Popup, Palette::DARK.raised),
        ] {
            let Shape::Vec(shapes) = shape(&ctx, id, rect, 28.0, kind, &Palette::DARK) else {
                panic!("not solid");
            };
            let Some(Shape::Rect(panel)) = shapes.last() else {
                panic!("no panel");
            };
            assert_eq!((panel.rect, panel.fill), (rect, fill));
            assert_eq!(fill.a(), 255, "nothing shows through a solid panel");
        }
    }
}
