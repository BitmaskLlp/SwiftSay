//! Lightweight always-on-top, non-focus-stealing bottom-center pill overlay for Linux.
//!
//! Uses an X11/XWayland `override_redirect` 32-bit ARGB window so it renders with true
//! rounded transparency at the exact bottom-center of the active monitor on both X11 and
//! GNOME/Wayland (via XWayland) without covering, resizing, or stealing focus from any
//! desktop application.

use std::{
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

use x11rb::{
    connection::Connection,
    protocol::{
        randr::ConnectionExt as _,
        shape,
        xproto::{
            Atom, AtomEnum, ColormapAlloc, ConfigureWindowAux, ConnectionExt as _, CreateGCAux,
            CreateWindowAux, ImageFormat, PropMode, StackMode, VisualClass, Window, WindowClass,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

use crate::OverlayState;

const PILL_WIDTH: u16 = 228;
const PILL_HEIGHT: u16 = 44;
const BOTTOM_MARGIN: i32 = 42;
const FRAME_INTERVAL: Duration = Duration::from_millis(33);

#[derive(Clone, Copy)]
struct SharedState {
    state: OverlayState,
    running: bool,
}

pub(crate) struct NativeOverlay {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl NativeOverlay {
    pub(crate) fn start() -> Option<Self> {
        let (connection, screen_index) = x11rb::connect(None).ok()?;
        let visual = find_argb_visual(&connection, screen_index)?;
        let shared = Arc::new((
            Mutex::new(SharedState {
                state: OverlayState::Hidden,
                running: true,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("swiftsay-overlay".into())
            .spawn(move || {
                if let Ok(mut surface) = Surface::new(connection, screen_index, visual) {
                    run_loop(&mut surface, &worker_shared);
                }
            })
            .ok()?;
        Some(Self {
            shared,
            worker: Some(worker),
        })
    }

    pub(crate) fn update(&self, state: OverlayState) {
        let (lock, signal) = &*self.shared;
        let mut shared = lock.lock().unwrap();
        if shared.state != state {
            shared.state = state;
            signal.notify_one();
        }
    }
}

impl Drop for NativeOverlay {
    fn drop(&mut self) {
        let (lock, signal) = &*self.shared;
        {
            let mut shared = lock.lock().unwrap();
            shared.running = false;
            shared.state = OverlayState::Hidden;
            signal.notify_one();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn find_argb_visual(connection: &RustConnection, screen_index: usize) -> Option<u32> {
    let screen = connection.setup().roots.get(screen_index)?;
    for depth in &screen.allowed_depths {
        if depth.depth != 32 {
            continue;
        }
        for visual in &depth.visuals {
            if visual.class == VisualClass::TRUE_COLOR
                && visual.red_mask == 0x00ff_0000
                && visual.green_mask == 0x0000_ff00
                && visual.blue_mask == 0x0000_00ff
            {
                return Some(visual.visual_id);
            }
        }
    }
    None
}

struct Surface {
    connection: RustConnection,
    screen_index: usize,
    root: Window,
    window: Window,
    colormap: u32,
    gc: u32,
    mapped: bool,
    buffer: Vec<u8>,
    bg_cache: Vec<u8>,
    bg_theme: Option<([u8; 3], [u8; 3])>,
}

impl Surface {
    fn new(
        connection: RustConnection,
        screen_index: usize,
        visual: u32,
    ) -> Result<Self, x11rb::errors::ReplyOrIdError> {
        let root = connection.setup().roots[screen_index].root;
        let colormap = connection.generate_id()?;
        connection.create_colormap(ColormapAlloc::NONE, colormap, root, visual)?;

        let window = connection.generate_id()?;
        let (x, y) = bottom_center_position(&connection, screen_index, root);
        let values = CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .override_redirect(1)
            .colormap(colormap);
        connection.create_window(
            32,
            window,
            root,
            x,
            y,
            PILL_WIDTH,
            PILL_HEIGHT,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &values,
        )?;

        set_overlay_hints(&connection, window);

        // Empty input shape makes the pill click-through so it never steals focus or blocks clicks.
        let _ = shape::rectangles(
            &connection,
            shape::SO::SET,
            shape::SK::INPUT,
            x11rb::protocol::xproto::ClipOrdering::UNSORTED,
            window,
            0,
            0,
            &[],
        );

        let gc = connection.generate_id()?;
        connection.create_gc(gc, window, &CreateGCAux::new())?;
        connection.flush()?;

        Ok(Self {
            connection,
            screen_index,
            root,
            window,
            colormap,
            gc,
            mapped: false,
            buffer: vec![0; usize::from(PILL_WIDTH) * usize::from(PILL_HEIGHT) * 4],
            bg_cache: vec![0; usize::from(PILL_WIDTH) * usize::from(PILL_HEIGHT) * 4],
            bg_theme: None,
        })
    }

    fn show(&mut self, state: OverlayState, tick: u64, smoothed_level: f32) {
        if !self.mapped {
            let (x, y) = bottom_center_position(&self.connection, self.screen_index, self.root);
            let _ = self.connection.configure_window(
                self.window,
                &ConfigureWindowAux::new()
                    .x(i32::from(x))
                    .y(i32::from(y))
                    .width(u32::from(PILL_WIDTH))
                    .height(u32::from(PILL_HEIGHT))
                    .stack_mode(StackMode::ABOVE),
            );
            let _ = self.connection.map_window(self.window);
            self.mapped = true;
        }
        render_pill_cached(
            &mut self.buffer,
            &mut self.bg_cache,
            &mut self.bg_theme,
            usize::from(PILL_WIDTH),
            usize::from(PILL_HEIGHT),
            state,
            tick,
            smoothed_level,
        );
        let _ = self.connection.put_image(
            ImageFormat::Z_PIXMAP,
            self.window,
            self.gc,
            PILL_WIDTH,
            PILL_HEIGHT,
            0,
            0,
            0,
            32,
            &self.buffer,
        );
        let _ = self.connection.flush();
    }

    fn hide(&mut self) {
        if self.mapped {
            let _ = self.connection.unmap_window(self.window);
            let _ = self.connection.flush();
            self.mapped = false;
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.hide();
        let _ = self.connection.free_gc(self.gc);
        let _ = self.connection.destroy_window(self.window);
        let _ = self.connection.free_colormap(self.colormap);
        let _ = self.connection.flush();
    }
}

fn intern(connection: &RustConnection, name: &[u8]) -> Option<Atom> {
    connection
        .intern_atom(false, name)
        .ok()?
        .reply()
        .ok()
        .map(|reply| reply.atom)
}

fn set_overlay_hints(connection: &RustConnection, window: Window) {
    if let (Some(wm_type), Some(notification)) = (
        intern(connection, b"_NET_WM_WINDOW_TYPE"),
        intern(connection, b"_NET_WM_WINDOW_TYPE_NOTIFICATION"),
    ) {
        let _ = connection.change_property32(
            PropMode::REPLACE,
            window,
            wm_type,
            AtomEnum::ATOM,
            &[notification],
        );
    }
    if let Some(wm_state) = intern(connection, b"_NET_WM_STATE") {
        let states: Vec<Atom> = [
            b"_NET_WM_STATE_ABOVE".as_slice(),
            b"_NET_WM_STATE_STICKY".as_slice(),
            b"_NET_WM_STATE_SKIP_TASKBAR".as_slice(),
            b"_NET_WM_STATE_SKIP_PAGER".as_slice(),
        ]
        .into_iter()
        .filter_map(|atom| intern(connection, atom))
        .collect();
        if !states.is_empty() {
            let _ = connection.change_property32(
                PropMode::REPLACE,
                window,
                wm_state,
                AtomEnum::ATOM,
                &states,
            );
        }
    }
    let _ = connection.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        b"SwiftSay Listening",
    );
    let _ = connection.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"swiftsay-overlay\0SwiftSay\0",
    );
}

fn bottom_center_position(
    connection: &RustConnection,
    screen_index: usize,
    root: Window,
) -> (i16, i16) {
    let screen = &connection.setup().roots[screen_index];
    let mut area = (
        0_i32,
        0_i32,
        i32::from(screen.width_in_pixels),
        i32::from(screen.height_in_pixels),
    );

    if let Some(monitors) = connection
        .randr_get_monitors(root, true)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        && !monitors.monitors.is_empty()
    {
        let pointer = connection
            .query_pointer(root)
            .ok()
            .and_then(|cookie| cookie.reply().ok());
        let chosen = pointer
            .and_then(|ptr| {
                let px = i32::from(ptr.root_x);
                let py = i32::from(ptr.root_y);
                monitors.monitors.iter().find(|monitor| {
                    let mx = i32::from(monitor.x);
                    let my = i32::from(monitor.y);
                    let mw = i32::from(monitor.width);
                    let mh = i32::from(monitor.height);
                    px >= mx && px < mx + mw && py >= my && py < my + mh
                })
            })
            .or_else(|| monitors.monitors.iter().find(|monitor| monitor.primary))
            .unwrap_or(&monitors.monitors[0]);
        area = (
            i32::from(chosen.x),
            i32::from(chosen.y),
            i32::from(chosen.width),
            i32::from(chosen.height),
        );
    }

    let (mx, my, mw, mh) = area;
    let x = mx + (mw - i32::from(PILL_WIDTH)) / 2;
    let y = my + mh - i32::from(PILL_HEIGHT) - BOTTOM_MARGIN;
    (
        x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
        y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
    )
}

fn run_loop(surface: &mut Surface, shared: &(Mutex<SharedState>, Condvar)) {
    let (lock, signal) = shared;
    let mut tick: u64 = 0;
    let mut smoothed_level = 0.0_f32;
    loop {
        let state = {
            let mut guard = lock.lock().unwrap();
            while guard.running && guard.state == OverlayState::Hidden {
                surface.hide();
                smoothed_level = 0.0;
                guard = signal.wait(guard).unwrap();
            }
            if !guard.running {
                break;
            }
            guard.state
        };

        let target_level = match state {
            OverlayState::Listening { level, .. } => level.clamp(0.0, 1.0).sqrt(),
            _ => 0.0,
        };
        let alpha = if target_level > smoothed_level {
            0.48
        } else {
            0.20
        };
        smoothed_level += (target_level - smoothed_level) * alpha;

        surface.show(state, tick, smoothed_level);
        tick = tick.wrapping_add(1);

        let animating = matches!(
            state,
            OverlayState::Listening { .. } | OverlayState::Processing
        );
        let mut guard = lock.lock().unwrap();
        if !guard.running {
            break;
        }
        if animating {
            if guard.state == state {
                let _ = signal.wait_timeout(guard, FRAME_INTERVAL).unwrap();
            }
        } else {
            // Static states (Ready, Error) render once and sleep with 0% CPU until state changes.
            while guard.running && guard.state == state {
                guard = signal.wait(guard).unwrap();
            }
        }
    }
    surface.hide();
}

struct Canvas<'a> {
    buf: &'a mut [u8],
    width: usize,
    height: usize,
}

impl Canvas<'_> {
    fn blend_pixel(&mut self, x: i32, y: i32, rgba: [u8; 4]) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || rgba[3] == 0 {
            return;
        }
        let idx = (y as usize * self.width + x as usize) * 4;
        let sa = f32::from(rgba[3]) / 255.0;
        let sr = f32::from(rgba[0]) * sa;
        let sg = f32::from(rgba[1]) * sa;
        let sb = f32::from(rgba[2]) * sa;

        let inv = 1.0 - sa;
        let db = f32::from(self.buf[idx]);
        let dg = f32::from(self.buf[idx + 1]);
        let dr = f32::from(self.buf[idx + 2]);
        let da = f32::from(self.buf[idx + 3]) / 255.0;

        let out_a = (sa + da * inv).clamp(0.0, 1.0);
        self.buf[idx] = (sb + db * inv).round().clamp(0.0, 255.0) as u8;
        self.buf[idx + 1] = (sg + dg * inv).round().clamp(0.0, 255.0) as u8;
        self.buf[idx + 2] = (sr + dr * inv).round().clamp(0.0, 255.0) as u8;
        self.buf[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    fn circle(&mut self, cx: f32, cy: f32, radius: f32, rgb: [u8; 3], max_alpha: u8) {
        let min_x = ((cx - radius - 2.0).floor() as i32).max(0);
        let max_x = ((cx + radius + 2.0).ceil() as i32).min(self.width as i32 - 1);
        let min_y = ((cy - radius - 2.0).floor() as i32).max(0);
        let max_y = ((cy + radius + 2.0).ceil() as i32).min(self.height as i32 - 1);
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let dist = ((x as f32 + 0.5) - cx).hypot((y as f32 + 0.5) - cy) - radius;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let a = (cov * f32::from(max_alpha)).round() as u8;
                    self.blend_pixel(x, y, [rgb[0], rgb[1], rgb[2], a]);
                }
            }
        }
    }

    fn bar(&mut self, cx: f32, cy: f32, bar_w: f32, bar_h: f32, rgba: [u8; 4]) {
        let half_w = bar_w * 0.5;
        let half_h = bar_h * 0.5;
        let r = half_w.min(half_h);
        let min_x = ((cx - half_w - 2.0).floor() as i32).max(0);
        let max_x = ((cx + half_w + 2.0).ceil() as i32).min(self.width as i32 - 1);
        let min_y = ((cy - half_h - 2.0).floor() as i32).max(0);
        let max_y = ((cy + half_h + 2.0).ceil() as i32).min(self.height as i32 - 1);
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let d = sdf_rounded_rect(x as f32 + 0.5, y as f32 + 0.5, cx, cy, half_w, half_h, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let a = (cov * f32::from(rgba[3])).round() as u8;
                    self.blend_pixel(x, y, [rgba[0], rgba[1], rgba[2], a]);
                }
            }
        }
    }

    fn text(&mut self, x0: i32, y0: i32, text: &str, rgb: [u8; 3]) {
        let scale = 2;
        let mut cursor_x = x0;
        for ch in text.chars() {
            let rows = glyph(ch);
            let glyph_w = if ch == ':' { 3 } else { 5 };
            for (ry, bits) in rows.iter().enumerate() {
                for rx in 0..5 {
                    if (bits & (1 << (4 - rx))) != 0 {
                        let px_offset = if ch == ':' { rx - 1 } else { rx };
                        for sy in 0..scale {
                            for sx in 0..scale {
                                self.blend_pixel(
                                    cursor_x + px_offset * scale + sx,
                                    y0 + ry as i32 * scale + sy,
                                    [rgb[0], rgb[1], rgb[2], 235],
                                );
                            }
                        }
                    }
                }
            }
            cursor_x += (glyph_w + 1) * scale;
        }
    }
}

fn sdf_rounded_rect(px: f32, py: f32, cx: f32, cy: f32, half_w: f32, half_h: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (half_w - r);
    let qy = (py - cy).abs() - (half_h - r);
    let out = (qx.max(0.0).hypot(qy.max(0.0))) - r;
    let inside = qx.max(qy).min(0.0);
    out + inside
}

fn glyph(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
        '1' => [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
        '2' => [0x0e, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1f],
        '3' => [0x0e, 0x11, 0x01, 0x06, 0x01, 0x11, 0x0e],
        '4' => [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
        '5' => [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e],
        '6' => [0x06, 0x08, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        '7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
        '9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x02, 0x0c],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        'O' => [0x0e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        _ => [0; 7],
    }
}

fn render_capsule_bg(
    buf: &mut [u8],
    width: usize,
    height: usize,
    fill_rgb: [u8; 3],
    border_rgb: [u8; 3],
) {
    buf.fill(0);
    let mut canvas = Canvas { buf, width, height };
    let wf = width as f32;
    let hf = height as f32;
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let half_w = wf * 0.5 - 1.5;
    let half_h = hf * 0.5 - 1.5;
    let radius = half_h;

    for y in 0..height {
        for x in 0..width {
            let d = sdf_rounded_rect(
                x as f32 + 0.5,
                y as f32 + 0.5,
                cx,
                cy,
                half_w,
                half_h,
                radius,
            );
            let outer_cov = (0.5 - d).clamp(0.0, 1.0);
            if outer_cov <= 0.0 {
                continue;
            }
            let inner_cov = (0.5 - (d + 1.5)).clamp(0.0, 1.0);
            let fill_a = (outer_cov * 244.0).round() as u8;
            canvas.blend_pixel(
                x as i32,
                y as i32,
                [fill_rgb[0], fill_rgb[1], fill_rgb[2], fill_a],
            );
            let border_cov = (outer_cov - inner_cov).clamp(0.0, 1.0);
            if border_cov > 0.0 {
                let border_a = (border_cov * 235.0).round() as u8;
                canvas.blend_pixel(
                    x as i32,
                    y as i32,
                    [border_rgb[0], border_rgb[1], border_rgb[2], border_a],
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_pill_cached(
    buf: &mut [u8],
    bg_cache: &mut [u8],
    bg_theme: &mut Option<([u8; 3], [u8; 3])>,
    width: usize,
    height: usize,
    state: OverlayState,
    tick: u64,
    smoothed_level: f32,
) {
    // Distinct pill color themes per phase:
    // - Listening: crimson-red recording pill
    // - Near limit: warm amber warning pill
    // - Processing / Transcribing: deep indigo-blue pill
    let (fill_rgb, border_rgb, dot_rgb, wave_rgb) = match state {
        OverlayState::Listening {
            near_limit: true, ..
        } => ([36, 25, 13], [217, 150, 36], [245, 158, 11], [251, 191, 36]),
        OverlayState::Listening { .. } => {
            ([34, 16, 19], [220, 68, 72], [248, 82, 82], [252, 165, 165])
        }
        OverlayState::Processing => (
            [15, 24, 44],
            [68, 138, 255],
            [96, 165, 250],
            [147, 197, 253],
        ),
        OverlayState::Ready => ([18, 30, 22], [60, 145, 88], [74, 222, 128], [74, 222, 128]),
        OverlayState::Error => (
            [36, 16, 16],
            [190, 58, 52],
            [248, 113, 113],
            [248, 113, 113],
        ),
        OverlayState::Hidden => {
            buf.fill(0);
            return;
        }
    };

    if *bg_theme != Some((fill_rgb, border_rgb)) {
        render_capsule_bg(bg_cache, width, height, fill_rgb, border_rgb);
        *bg_theme = Some((fill_rgb, border_rgb));
    }
    buf.copy_from_slice(bg_cache);

    let mut canvas = Canvas { buf, width, height };
    let cy = height as f32 * 0.5;

    // Pulsing status dot on the left.
    let phase = tick as f32 * 0.16;
    let pulse = phase.sin() * 0.5 + 0.5;
    let halo_radius = match state {
        OverlayState::Listening { .. } | OverlayState::Processing => 7.2 + pulse * 3.0,
        _ => 7.5,
    };
    let halo_alpha = match state {
        OverlayState::Listening { .. } | OverlayState::Processing => (44.0 + pulse * 48.0) as u8,
        _ => 56,
    };
    canvas.circle(23.0, cy, halo_radius, dot_rgb, halo_alpha);
    canvas.circle(23.0, cy, 4.4, dot_rgb, 255);

    // 15-bar reactive SwiftSay waveform in the middle.
    const BARS: usize = 15;
    const ENVELOPE: [f32; BARS] = [
        0.28, 0.44, 0.62, 0.78, 0.92, 1.0, 0.94, 0.88, 0.94, 1.0, 0.92, 0.78, 0.62, 0.44, 0.28,
    ];
    let wave_phase = tick as f32 * 0.24;
    for (index, envelope) in ENVELOPE.into_iter().enumerate() {
        let bx = 46.0 + index as f32 * 7.2;
        let ripple = (wave_phase + index as f32 * 0.55).sin() * 0.5 + 0.5;
        let bh = match state {
            OverlayState::Listening { .. } => {
                let energy = (0.14 + 0.10 * ripple + smoothed_level * (0.62 + 0.38 * ripple))
                    .clamp(0.0, 1.0);
                4.0 + 22.0 * envelope * energy
            }
            OverlayState::Processing => 4.5 + 11.0 * envelope * ripple,
            OverlayState::Ready => 5.0 + 6.0 * envelope,
            OverlayState::Error => 5.0,
            OverlayState::Hidden => 0.0,
        };
        canvas.bar(
            bx,
            cy,
            3.0,
            bh,
            [wave_rgb[0], wave_rgb[1], wave_rgb[2], 240],
        );
    }

    // Right status readout: live MM:SS timer while listening, animated dots while transcribing.
    match state {
        OverlayState::Listening { seconds, .. } => {
            let label = format!("{:02}:{:02}", (seconds / 60).min(99), seconds % 60);
            canvas.text(160, (height as i32 - 14) / 2, &label, [238, 243, 237]);
        }
        OverlayState::Processing => {
            for dot in 0..3 {
                let active =
                    ((wave_phase * 0.9 + dot as f32 * 1.1).sin() * 0.5 + 0.5).clamp(0.0, 1.0);
                let alpha = (95.0 + active * 155.0) as u8;
                canvas.circle(
                    174.0 + dot as f32 * 12.0,
                    cy,
                    2.6 + active * 0.8,
                    [147, 197, 253],
                    alpha,
                );
            }
        }
        OverlayState::Ready => {
            canvas.text(174, (height as i32 - 14) / 2, "OK", [134, 239, 172]);
        }
        OverlayState::Error => {
            canvas.text(182, (height as i32 - 14) / 2, "!", [248, 113, 113]);
        }
        OverlayState::Hidden => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pill_renders_transparent_corners_and_visible_center_across_states() {
        let w = usize::from(PILL_WIDTH);
        let h = usize::from(PILL_HEIGHT);
        let mut buf = vec![0u8; w * h * 4];
        let mut bg_cache = vec![0u8; w * h * 4];
        let mut bg_border = None;
        for state in [
            OverlayState::Listening {
                seconds: 12,
                level: 0.4,
                near_limit: false,
            },
            OverlayState::Listening {
                seconds: 115,
                level: 0.8,
                near_limit: true,
            },
            OverlayState::Processing,
            OverlayState::Ready,
            OverlayState::Error,
        ] {
            render_pill_cached(
                &mut buf,
                &mut bg_cache,
                &mut bg_border,
                w,
                h,
                state,
                10,
                0.5,
            );
            // Top-left corner outside rounded capsule must remain fully transparent.
            assert_eq!(buf[3], 0);
            // Center of pill must be rendered.
            let center = ((h / 2) * w + (w / 2)) * 4;
            assert!(buf[center + 3] > 200);
        }
    }
}
