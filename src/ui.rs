use crate::{
    appimage::{self, Meta},
    state::{App, State},
    update::{self, Remote},
};
use fontdue::{Font, FontSettings, Metrics};
use std::{
    collections::HashMap,
    fs,
    num::NonZeroU32,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};
use tiny_skia::{Color, FillRule, FilterQuality, Paint, PathBuilder, Pixmap, PixmapPaint, Transform};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::{Key, NamedKey},
    platform::wayland::WindowAttributesExtWayland,
    window::{Window, WindowId},
};

const FG: [u8; 3] = [235, 235, 242];
const DIM: [u8; 3] = [150, 152, 162];
const GREEN: [u8; 3] = [110, 200, 130];
const RED: [u8; 3] = [235, 110, 110];
const ACCENT: [u8; 3] = [120, 160, 255];

pub enum Mode {
    Manage,
    Install(PathBuf),
}

pub enum Ev {
    Installed(Result<App, String>),
    Checked(String, Result<Option<Remote>, String>),
    Updated(String, Result<App, String>),
}

#[derive(Clone)]
enum Action {
    Install,
    RunOnce,
    Launch,
    Close,
    CheckAll,
    UpdateAll,
    Update(String),
    Remove(String),
}

enum Status {
    Idle,
    NoInfo,
    Checking,
    Current,
    Available(Remote),
    Updating,
    Failed(String),
}

enum Phase {
    Ask,
    Working,
    Done(App),
    Failed(String),
}

struct Row {
    app: App,
    status: Status,
    icon: Option<Pixmap>,
}

#[derive(Clone, Copy)]
struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}
impl R {
    fn has(&self, p: (f32, f32)) -> bool {
        p.0 >= self.x && p.0 <= self.x + self.w && p.1 >= self.y && p.1 <= self.y + self.h
    }
}

// ---------- text ----------
struct Fonts {
    font: Font,
    cache: HashMap<(char, u32), (Metrics, Vec<u8>)>,
}
impl Fonts {
    fn glyph(&mut self, c: char, size: f32) -> &(Metrics, Vec<u8>) {
        let key = (c, size.round().max(1.0) as u32);
        let font = &self.font;
        self.cache.entry(key).or_insert_with(|| font.rasterize(c, key.1 as f32))
    }
    fn width(&self, s: &str, size: f32) -> f32 {
        s.chars().map(|c| self.font.metrics(c, size).advance_width).sum()
    }
    fn fit(&self, s: &str, size: f32, maxw: f32) -> String {
        if self.width(s, size) <= maxw {
            return s.to_string();
        }
        let mut o = String::new();
        for c in s.chars() {
            let mut t = o.clone();
            t.push(c);
            t.push('…');
            if self.width(&t, size) > maxw {
                break;
            }
            o.push(c);
        }
        o.push('…');
        o
    }
    /// x, y (baseline) and size are in physical pixels.
    fn text(&mut self, pm: &mut Pixmap, s: &str, x: f32, y: f32, size: f32, col: [u8; 3]) {
        let (w, h) = (pm.width() as i32, pm.height() as i32);
        let mut pen = x;
        for c in s.chars() {
            let (m, bmp) = self.glyph(c, size);
            let gx = pen.round() as i32 + m.xmin;
            let gy = y.round() as i32 - m.height as i32 - m.ymin;
            let d = pm.data_mut();
            for row in 0..m.height {
                for cx in 0..m.width {
                    let a = bmp[row * m.width + cx] as u32;
                    if a == 0 {
                        continue;
                    }
                    let (px, py) = (gx + cx as i32, gy + row as i32);
                    if px < 0 || py < 0 || px >= w || py >= h {
                        continue;
                    }
                    let i = ((py * w + px) * 4) as usize;
                    for k in 0..3 {
                        d[i + k] = ((col[k] as u32 * a + d[i + k] as u32 * (255 - a)) / 255) as u8;
                    }
                }
            }
            pen += m.advance_width;
        }
    }
}

fn load_font() -> Option<Font> {
    let mut cands: Vec<String> = vec![];
    if let Ok(o) = Command::new("fc-match").args(["-f", "%{file}", "sans"]).output() {
        cands.push(String::from_utf8_lossy(&o.stdout).to_string());
    }
    for p in [
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    ] {
        cands.push(p.into());
    }
    cands
        .iter()
        .filter_map(|p| fs::read(p).ok())
        .find_map(|b| Font::from_bytes(b, FontSettings::default()).ok())
}

// ---------- drawing helpers ----------
fn rrect(pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, c: [u8; 4]) {
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    if let Some(p) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(c[0], c[1], c[2], c[3]);
        paint.anti_alias = true;
        pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn blit(pm: &mut Pixmap, ic: &Pixmap, x: f32, y: f32, size: f32) {
    let n = size.round().max(1.0) as u32;
    if let Some(mut t) = Pixmap::new(n, n) {
        let sc = (n as f32 / ic.width() as f32).min(n as f32 / ic.height() as f32);
        let ox = (n as f32 - ic.width() as f32 * sc) / 2.0;
        let oy = (n as f32 - ic.height() as f32 * sc) / 2.0;
        let p = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
        t.draw_pixmap(0, 0, ic.as_ref(), &p, Transform::from_row(sc, 0.0, 0.0, sc, ox, oy), None);
        pm.draw_pixmap(
            x.round() as i32,
            y.round() as i32,
            t.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
    }
}

fn spawn(p: &Path) {
    let _ = Command::new(p)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn load_icon(p: &Option<PathBuf>) -> Option<Pixmap> {
    let p = p.as_ref()?;
    if p.extension()?.to_str()? != "png" {
        return None;
    }
    Pixmap::decode_png(&fs::read(p).ok()?).ok()
}

// ---------- the app ----------
struct Gui {
    proxy: EventLoopProxy<Ev>,
    win: Option<Arc<Window>>,
    surf: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    fonts: Fonts,
    s: f32,
    mouse: (f32, f32),
    hits: Vec<(R, Action)>,
    scroll: f32,
    manage: bool,
    src: PathBuf,
    meta: Option<Result<Meta, String>>,
    phase: Phase,
    icon: Option<Pixmap>,
    rows: Vec<Row>,
}

pub fn run(mode: Mode) {
    let Some(font) = load_font() else {
        eprintln!("appimgr: no usable font found (install dejavu or noto fonts)");
        std::process::exit(1);
    };
    let el = match EventLoop::<Ev>::with_user_event().build() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("appimgr: cannot open a display: {e}");
            std::process::exit(1);
        }
    };
    el.set_control_flow(ControlFlow::Wait);
    let mut g = Gui::new(el.create_proxy(), font, mode);
    el.run_app(&mut g).unwrap();
}

impl Gui {
    fn new(proxy: EventLoopProxy<Ev>, font: Font, mode: Mode) -> Gui {
        let mut g = Gui {
            proxy,
            win: None,
            surf: None,
            fonts: Fonts { font, cache: HashMap::new() },
            s: 1.0,
            mouse: (-1.0, -1.0),
            hits: vec![],
            scroll: 0.0,
            manage: false,
            src: PathBuf::new(),
            meta: None,
            phase: Phase::Ask,
            icon: None,
            rows: vec![],
        };
        match mode {
            Mode::Manage => {
                g.manage = true;
                g.rows = State::load()
                    .apps
                    .into_iter()
                    .map(|a| Row { icon: load_icon(&a.icon), status: Status::Idle, app: a })
                    .collect();
            }
            Mode::Install(p) => {
                let m = appimage::inspect(&p);
                if let Ok(m) = &m {
                    if let Some((b, false)) = &m.icon {
                        g.icon = Pixmap::decode_png(b).ok();
                    }
                }
                g.meta = Some(m);
                g.src = p;
            }
        }
        g
    }

    fn redraw_req(&self) {
        if let Some(w) = &self.win {
            w.request_redraw();
        }
    }

    fn t(&mut self, pm: &mut Pixmap, s: &str, x: f32, y: f32, size: f32, c: [u8; 3]) {
        let k = self.s;
        self.fonts.text(pm, s, x * k, y * k, size * k, c);
    }

    fn button(&mut self, pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, label: &str, a: Action, kind: u8) {
        let r = R { x, y, w, h };
        let base: [u8; 4] = match kind {
            0 => [52, 54, 62, 255],
            1 => [70, 115, 235, 255],
            _ => [150, 60, 60, 255],
        };
        let c = if r.has(self.mouse) {
            [base[0].saturating_add(18), base[1].saturating_add(18), base[2].saturating_add(18), 255]
        } else {
            base
        };
        let k = self.s;
        rrect(pm, x * k, y * k, w * k, h * k, 6.0 * k, c);
        let tw = self.fonts.width(label, 13.0 * k) / k;
        self.t(pm, label, x + (w - tw) / 2.0, y + h / 2.0 + 5.0, 13.0, [240, 240, 245]);
        self.hits.push((r, a));
    }

    fn render(&mut self, w: u32, h: u32) -> Pixmap {
        let mut pm = Pixmap::new(w, h).unwrap();
        pm.fill(Color::from_rgba8(30, 31, 36, 255));
        self.hits.clear();
        if self.manage {
            self.draw_manage(&mut pm);
        } else {
            self.draw_install(&mut pm);
        }
        pm
    }

    fn draw_install(&mut self, pm: &mut Pixmap) {
        let k = self.s;
        let (lw, lh) = (pm.width() as f32 / k, pm.height() as f32 / k);
        let (name, sub, upd) = match &self.meta {
            Some(Ok(m)) => (
                m.name.clone(),
                m.version.clone().map(|v| format!("Version {v}")).unwrap_or_default(),
                if m.update_info.is_some() {
                    "Auto-update: supported".to_string()
                } else {
                    "Auto-update: not available (no update info embedded)".to_string()
                },
            ),
            Some(Err(e)) => ("Cannot read this AppImage".to_string(), e.clone(), String::new()),
            None => (String::new(), String::new(), String::new()),
        };
        match &self.icon {
            Some(ic) => blit(pm, ic, 24.0 * k, 24.0 * k, 72.0 * k),
            None => rrect(pm, 24.0 * k, 24.0 * k, 72.0 * k, 72.0 * k, 14.0 * k, [52, 54, 62, 255]),
        }
        let maxw = (lw - 112.0 - 24.0) * k;
        let name = self.fonts.fit(&name, 20.0 * k, maxw);
        let sub = self.fonts.fit(&sub, 13.0 * k, maxw);
        self.t(pm, &name, 112.0, 48.0, 20.0, FG);
        self.t(pm, &sub, 112.0, 72.0, 13.0, DIM);
        self.t(pm, &upd, 112.0, 92.0, 13.0, DIM);

        let ok = matches!(self.meta, Some(Ok(_)));
        let (msg, col) = match &self.phase {
            Phase::Ask if ok => ("Copy to ~/Applications and add it to your launcher?".to_string(), FG),
            Phase::Ask => ("You can still run it once.".to_string(), DIM),
            Phase::Working => ("Installing…".to_string(), DIM),
            Phase::Done(a) => (format!("Installed. Look for “{}” in your launcher.", a.name), GREEN),
            Phase::Failed(m) => (format!("Failed: {m}"), RED),
        };
        let msg = self.fonts.fit(&msg, 14.0 * k, (lw - 48.0) * k);
        self.t(pm, &msg, 24.0, 150.0, 14.0, col);

        let by = lh - 56.0;
        let mut x = lw - 24.0;
        let mut btn = |g: &mut Gui, pm: &mut Pixmap, label: &str, a: Action, kind: u8| {
            x -= 116.0;
            g.button(pm, x, by, 108.0, 34.0, label, a, kind);
            x -= 0.0;
        };
        match &self.phase {
            Phase::Ask => {
                btn(self, pm, "Close", Action::Close, 0);
                btn(self, pm, "Run once", Action::RunOnce, 0);
                if ok {
                    btn(self, pm, "Install", Action::Install, 1);
                }
            }
            Phase::Working => {}
            Phase::Done(_) => {
                btn(self, pm, "Close", Action::Close, 0);
                btn(self, pm, "Launch", Action::Launch, 1);
            }
            Phase::Failed(_) => btn(self, pm, "Close", Action::Close, 0),
        }
    }

    fn draw_manage(&mut self, pm: &mut Pixmap) {
        let k = self.s;
        let (lw, lh) = (pm.width() as f32 / k, pm.height() as f32 / k);
        let (rh, top) = (64.0, 64.0);
        let maxs = (self.rows.len() as f32 * rh - (lh - top)).max(0.0);
        self.scroll = self.scroll.clamp(0.0, maxs);
        let mut y = top - self.scroll;
        for i in 0..self.rows.len() {
            if y + rh > top && y < lh {
                self.draw_row(pm, i, y, lw, rh);
            }
            y += rh;
        }
        rrect(pm, 0.0, 0.0, lw * k, top * k, 0.0, [38, 39, 46, 255]);
        self.t(pm, "AppImages", 20.0, 40.0, 18.0, FG);
        self.button(pm, lw - 20.0 - 100.0, 14.0, 100.0, 36.0, "Update all", Action::UpdateAll, 1);
        self.button(pm, lw - 20.0 - 208.0, 14.0, 100.0, 36.0, "Check all", Action::CheckAll, 0);
        if self.rows.is_empty() {
            self.t(pm, "Nothing installed yet. Open an .AppImage with this app to install it.", 20.0, top + 40.0, 14.0, DIM);
        }
    }

    fn draw_row(&mut self, pm: &mut Pixmap, i: usize, y: f32, lw: f32, rh: f32) {
        let k = self.s;
        rrect(pm, 12.0 * k, (y + 4.0) * k, (lw - 24.0) * k, (rh - 8.0) * k, 8.0 * k, [40, 41, 48, 255]);
        if let Some(ic) = &self.rows[i].icon {
            blit(pm, ic, 22.0 * k, (y + 12.0) * k, 40.0 * k);
        }
        let name = self.rows[i].app.name.clone();
        let slug = self.rows[i].app.slug.clone();
        let (txt, col) = match &self.rows[i].status {
            Status::Idle => ("Not checked".to_string(), DIM),
            Status::NoInfo => ("No update info embedded".to_string(), DIM),
            Status::Checking => ("Checking…".to_string(), DIM),
            Status::Current => ("Up to date".to_string(), GREEN),
            Status::Available(_) => ("Update available".to_string(), ACCENT),
            Status::Updating => ("Updating…".to_string(), DIM),
            Status::Failed(m) => (format!("Error: {m}"), RED),
        };
        let can_update = matches!(self.rows[i].status, Status::Available(_));
        let maxw = (lw - 72.0 - 200.0) * k;
        let name = self.fonts.fit(&name, 15.0 * k, maxw);
        let txt = self.fonts.fit(&txt, 12.0 * k, maxw);
        self.t(pm, &name, 72.0, y + 28.0, 15.0, FG);
        self.t(pm, &txt, 72.0, y + 47.0, 12.0, col);
        self.button(pm, lw - 20.0 - 80.0, y + 16.0, 80.0, 32.0, "Remove", Action::Remove(slug.clone()), 2);
        if can_update {
            self.button(pm, lw - 20.0 - 168.0, y + 16.0, 80.0, 32.0, "Update", Action::Update(slug), 1);
        }
    }

    fn check_all(&mut self) {
        let mut todo = vec![];
        for r in &mut self.rows {
            if r.app.update_info.is_some() {
                r.status = Status::Checking;
                todo.push(r.app.clone());
            } else {
                r.status = Status::NoInfo;
            }
        }
        let p = self.proxy.clone();
        std::thread::spawn(move || {
            for a in todo {
                let _ = p.send_event(Ev::Checked(a.slug.clone(), update::check(&a)));
            }
        });
    }

    fn do_update(&mut self, slug: &str) {
        let p = self.proxy.clone();
        if let Some(r) = self.rows.iter_mut().find(|r| r.app.slug == slug) {
            let rem = match &r.status {
                Status::Available(x) => x.clone(),
                _ => return,
            };
            let a = r.app.clone();
            r.status = Status::Updating;
            std::thread::spawn(move || {
                let res = update::apply(&a, &rem);
                let _ = p.send_event(Ev::Updated(a.slug.clone(), res));
            });
        }
    }

    fn act(&mut self, a: Action, el: &ActiveEventLoop) {
        match a {
            Action::Close => el.exit(),
            Action::Install => {
                if let Some(Ok(m)) = &self.meta {
                    let (m, src, p) = (m.clone(), self.src.clone(), self.proxy.clone());
                    self.phase = Phase::Working;
                    std::thread::spawn(move || {
                        let _ = p.send_event(Ev::Installed(appimage::install(&src, &m)));
                    });
                }
            }
            Action::RunOnce => {
                let _ = appimage::make_exec(&self.src);
                spawn(&self.src);
                el.exit();
            }
            Action::Launch => {
                if let Phase::Done(a) = &self.phase {
                    spawn(&a.path);
                }
                el.exit();
            }
            Action::CheckAll => self.check_all(),
            Action::UpdateAll => {
                let slugs: Vec<String> = self
                    .rows
                    .iter()
                    .filter(|r| matches!(r.status, Status::Available(_)))
                    .map(|r| r.app.slug.clone())
                    .collect();
                for s in slugs {
                    self.do_update(&s);
                }
            }
            Action::Update(s) => self.do_update(&s),
            Action::Remove(s) => {
                if let Some(i) = self.rows.iter().position(|r| r.app.slug == s) {
                    let r = self.rows.remove(i);
                    appimage::remove(&r.app);
                }
            }
        }
        self.redraw_req();
    }

    fn hover_id(&self) -> Option<usize> {
        self.hits.iter().rposition(|(r, _)| r.has(self.mouse))
    }

    fn paint(&mut self) {
        let Some(win) = self.win.clone() else { return };
        let sz = win.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(sz.width), NonZeroU32::new(sz.height)) else { return };
        let pm = self.render(w.get(), h.get());
        let Some(surf) = self.surf.as_mut() else { return };
        if surf.resize(w, h).is_err() {
            return;
        }
        let Ok(mut buf) = surf.buffer_mut() else { return };
        for (d, s) in buf.iter_mut().zip(pm.data().chunks_exact(4)) {
            *d = (s[0] as u32) << 16 | (s[1] as u32) << 8 | s[2] as u32;
        }
        let _ = buf.present();
    }
}

impl ApplicationHandler<Ev> for Gui {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.win.is_some() {
            return;
        }
        let (w, h) = if self.manage { (680.0, 520.0) } else { (520.0, 280.0) };
        let attrs = Window::default_attributes()
            .with_title(if self.manage { "AppImage Manager" } else { "Install AppImage" })
            .with_inner_size(LogicalSize::new(w, h))
            .with_name("appimgr", "appimgr"); // Wayland app_id
        let win = Arc::new(el.create_window(attrs).unwrap());
        let ctx = softbuffer::Context::new(win.clone()).unwrap();
        self.surf = Some(softbuffer::Surface::new(&ctx, win.clone()).unwrap());
        self.s = win.scale_factor() as f32;
        self.win = Some(win);
        if self.manage {
            self.check_all();
        }
        self.redraw_req();
    }

    fn user_event(&mut self, _: &ActiveEventLoop, ev: Ev) {
        match ev {
            Ev::Installed(r) => {
                self.phase = match r {
                    Ok(a) => Phase::Done(a),
                    Err(e) => Phase::Failed(e),
                }
            }
            Ev::Checked(s, r) => {
                if let Some(row) = self.rows.iter_mut().find(|x| x.app.slug == s) {
                    row.status = match r {
                        Ok(Some(rem)) => Status::Available(rem),
                        Ok(None) => Status::Current,
                        Err(e) => Status::Failed(e),
                    };
                }
            }
            Ev::Updated(s, r) => {
                if let Some(row) = self.rows.iter_mut().find(|x| x.app.slug == s) {
                    match r {
                        Ok(a) => {
                            row.app = a;
                            row.status = Status::Current;
                        }
                        Err(e) => row.status = Status::Failed(e),
                    }
                }
            }
        }
        self.redraw_req();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::RedrawRequested => self.paint(),
            WindowEvent::Resized(_) => self.redraw_req(),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.s = scale_factor as f32;
                self.redraw_req();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let before = self.hover_id();
                self.mouse = (position.x as f32 / self.s, position.y as f32 / self.s);
                if before != self.hover_id() {
                    self.redraw_req();
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                if let Some(i) = self.hover_id() {
                    let a = self.hits[i].1.clone();
                    self.act(a, el);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y * 40.0,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / self.s,
                };
                self.scroll -= dy;
                self.redraw_req();
            }
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed && event.logical_key == Key::Named(NamedKey::Escape) =>
            {
                el.exit()
            }
            _ => {}
        }
    }
}
