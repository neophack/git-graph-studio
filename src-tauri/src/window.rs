//! The main window's platform chrome (module 1): devtools, the boot stamps, the asset
//! revalidation hook, WebKitGTK's DMABUF compat, and the keep-awake probe helper.
//! Extracted from lib.rs's composition root (P4-1).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Process-start stamp, so boot timings from the frontend are printed against the same clock.
static BOOT: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

pub fn boot_started() -> std::time::Instant {
    *BOOT.get_or_init(std::time::Instant::now)
}

/// One backend boot stamp, in the line format `scripts/boot-bench.mjs` parses:
/// `[boot] <stage>: +<ms> ms since process start`.
pub fn stamp(stage: &str) {
    println!(
        "[boot] {stage}: +{:.0} ms since process start",
        boot_started().elapsed().as_secs_f64() * 1000.0
    );
}

/// The automated harness runs' App Nap guard (macOS): an occluded or napping WKWebView
/// stops firing page timers, so the dev harness's bounded waits — and their timeouts —
/// stall for wall-clock minutes (the sandbox probe froze exactly there, at 0% CPU).
/// An NSProcessInfo activity assertion plus an always-on-top window keeps the run
/// alive to completion. Debug builds only, and only when a probe asked for the harness.
/// `pub` for lib.rs's run loop (same cfg there); every other target compiles neither
/// half.
#[cfg(all(debug_assertions, target_os = "macos"))]
pub fn keep_awake_for_probe_runs(window: &tauri::WebviewWindow) {
    let activity = hold_activity("ggs dev-harness probe run (GGS_DEV_HARNESS)");
    std::mem::forget(activity); // held for the process lifetime — endActivity never comes
    let _ = window.set_always_on_top(true);
}

/// One App Nap exclusion assertion (macOS): the same failure mode the probe guard above
/// documents, as the shipping Remote Access path — while remote sessions ride this
/// instance the app is exactly what macOS naps (the Relay webview is hidden by design,
/// the desktop window may be hidden too), and a napped process stalls the workbench
/// timers behind the Relay's coalescing windows, so the remote runs in lurches. Held for
/// the Relay webview's lifetime; `UserInitiatedAllowingIdleSystemSleep` so a session left
/// open in a browser tab never keeps the machine itself from sleeping. Unlike the probe
/// guard this is release too — the remote is the product here. No-op off macOS.
#[cfg(target_os = "macos")]
pub fn remote_sessions_awake(awake: bool) {
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

    /// The begin/end activity token. `Send` by hand for its one job — crossing from the
    /// control-channel thread that began it to whichever ends it.
    ///
    /// SAFETY: the token is an opaque NSObject with no thread affinity. Apple's activity
    /// API takes begin and end on any thread (NSProcessInfo itself is thread-safe, and
    /// the token is only ever fed back to `endActivity:`), so moving it between threads
    /// is what the API is designed for; objc2's blanket non-`Send` is conservatism about
    /// ObjC objects at large, not a real constraint here.
    struct Token(
        objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>,
    );
    unsafe impl Send for Token {}

    static HELD: std::sync::Mutex<Option<Token>> = std::sync::Mutex::new(None);
    let mut held = HELD.lock().unwrap_or_else(|p| p.into_inner());
    if awake {
        if held.is_none() {
            let reason = NSString::from_str("ggs remote sessions attached");
            *held = Some(Token(
                NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                    NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
                    &reason,
                ),
            ));
        }
    } else if let Some(activity) = held.take() {
        // SAFETY: the object is exactly what beginActivityWithOptions_reason returned.
        unsafe {
            NSProcessInfo::processInfo().endActivity(&activity.0);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn remote_sessions_awake(_awake: bool) {}

#[cfg(all(debug_assertions, target_os = "macos"))]
fn hold_activity(
    reason: &str,
) -> objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>> {
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
    // UserInitiated — the probe's own bar: nothing stalls a harness run, idle sleep
    // included. The remote path (remote_sessions_awake above) is the gentler variant.
    NSProcessInfo::processInfo().beginActivityWithOptions_reason(
        NSActivityOptions::UserInitiated,
        &NSString::from_str(reason),
    )
}

/// The Help menu's "Open Developer Tools" entry: the webview's own context menu is
/// suppressed (it otherwise shows the host browser's chrome - back/refresh/save as/print),
/// so this is the only way left to reach devtools once installed.
#[tauri::command]
pub fn open_devtools(window: tauri::WebviewWindow) {
    window.open_devtools();
}

#[tauri::command]
pub fn boot_stage(stage: String, page_ms: f64) {
    let line = format!(
        "[boot] {stage}: +{:.0} ms since process start (page: {:.0} ms)\n",
        boot_started().elapsed().as_secs_f64() * 1000.0,
        page_ms
    );
    print!("{line}");
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::temp_dir().join("git-graph-studio-boot.log"))
        .and_then(|mut file| std::io::Write::write_all(&mut file, line.as_bytes()));
}

/// Called by the frontend once the workbench shell has painted its first frame (or when a
/// fatal startup error needs to be shown). Reveals the main window and tears down the
/// cross-platform pure-Rust `softbuffer` startup splash window.
#[tauri::command]
pub fn boot_ready(app: tauri::AppHandle) {
    stamp("boot_ready received");
    boot_splash::dismiss(&app);
}

/// Cross-platform pure-Rust startup splash window (`softbuffer` + `png`).
///
/// Creates a lightweight native `tauri::Window` (no WebView) before the main WebView is
/// initialized, decodes the embedded `icon.png` with `png`, renders a High-DPI-aware dark
/// HUD splash card into a `u32` pixel buffer, and blits it directly to the window surface
/// via `softbuffer`. One unified, 100% safe-Rust implementation covers macOS, Windows, and
/// Linux (X11 & Wayland) with automatic redraw on resize/scale-factor changes and graceful
/// fallback if a display backend refuses software presentation.
pub mod boot_splash {
    use std::cell::RefCell;
    use std::io::Cursor;
    use std::num::NonZeroU32;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tauri::Manager;

    const SPLASH_LABEL: &str = "boot-splash";
    const LOGICAL_W: f64 = 460.0;
    const LOGICAL_H: f64 = 280.0;
    const FALLBACK_TIMEOUT: Duration = Duration::from_secs(10);
    const ICON_PNG: &[u8] = include_bytes!("../../static/icons/icon.png");

    static DISMISSED: AtomicBool = AtomicBool::new(false);

    /// Decoded RGBA8 bitmap.
    pub(crate) struct RgbaImage {
        pub(crate) width: u32,
        pub(crate) height: u32,
        pub(crate) pixels: Vec<u8>,
    }

    /// Main-thread splash resources. Field declaration order is load-bearing: `surface` and
    /// `_context` drop before `window`, keeping native window/display handles valid while
    /// `softbuffer` releases its backing store.
    struct SplashState {
        surface: Option<softbuffer::Surface<tauri::Window, tauri::Window>>,
        _context: Option<softbuffer::Context<tauri::Window>>,
        window: tauri::Window,
        icon: Option<RgbaImage>,
    }

    thread_local! {
        static SPLASH: RefCell<Option<SplashState>> = const { RefCell::new(None) };
    }

    pub(crate) fn decode_png(bytes: &[u8]) -> Option<RgbaImage> {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = decoder.read_info().ok()?;
        let buf_size = reader.output_buffer_size()?;
        let mut raw = vec![0u8; buf_size];
        let info = reader.next_frame(&mut raw).ok()?;
        let data = &raw[..info.buffer_size()];
        let pixel_count = (info.width as usize).checked_mul(info.height as usize)?;
        let mut rgba = Vec::with_capacity(pixel_count * 4);
        match info.color_type {
            png::ColorType::Rgba => rgba.extend_from_slice(data),
            png::ColorType::Rgb => {
                for chunk in data.chunks_exact(3) {
                    rgba.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for chunk in data.chunks_exact(2) {
                    rgba.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
                }
            }
            png::ColorType::Grayscale => {
                for &g in data {
                    rgba.extend_from_slice(&[g, g, g, 255]);
                }
            }
            png::ColorType::Indexed => return None,
        }
        if rgba.len() < pixel_count * 4 {
            return None;
        }
        Some(RgbaImage {
            width: info.width,
            height: info.height,
            pixels: rgba,
        })
    }

    #[inline]
    const fn pack_rgb(r: u8, g: u8, b: u8) -> u32 {
        ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
    }

    #[inline]
    fn blend_pixel(dst: u32, sr: u8, sg: u8, sb: u8, sa: u8) -> u32 {
        if sa == 0 {
            return dst;
        }
        if sa == 255 {
            return pack_rgb(sr, sg, sb);
        }
        let dr = (dst >> 16) & 0xff;
        let dg = (dst >> 8) & 0xff;
        let db = dst & 0xff;
        let a = sa as u32;
        let inv = 255 - a;
        let r = ((sr as u32 * a + dr * inv + 127) / 255) as u8;
        let g = ((sg as u32 * a + dg * inv + 127) / 255) as u8;
        let b = ((sb as u32 * a + db * inv + 127) / 255) as u8;
        pack_rgb(r, g, b)
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_rect(
        buf: &mut [u32],
        bw: i32,
        bh: i32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        color: u32,
    ) {
        let x0 = x.max(0).min(bw);
        let y0 = y.max(0).min(bh);
        let x1 = (x + w).max(0).min(bw);
        let y1 = (y + h).max(0).min(bh);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let bw_usize = bw as usize;
        for row in y0..y1 {
            let start = row as usize * bw_usize + x0 as usize;
            let end = row as usize * bw_usize + x1 as usize;
            buf[start..end].fill(color);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_rect_alpha(
        buf: &mut [u32],
        bw: i32,
        bh: i32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        r: u8,
        g: u8,
        b: u8,
        a: u8,
    ) {
        let x0 = x.max(0).min(bw);
        let y0 = y.max(0).min(bh);
        let x1 = (x + w).max(0).min(bw);
        let y1 = (y + h).max(0).min(bh);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let bw_usize = bw as usize;
        for row in y0..y1 {
            let base = row as usize * bw_usize;
            for col in x0..x1 {
                let idx = base + col as usize;
                buf[idx] = blend_pixel(buf[idx], r, g, b, a);
            }
        }
    }

    /// Bilinearly resamples and alpha-blends `icon` into `(dst_x, dst_y, dst_w, dst_h)`.
    #[allow(clippy::too_many_arguments)]
    fn blit_icon_bilinear(
        buf: &mut [u32],
        bw: i32,
        bh: i32,
        icon: &RgbaImage,
        dst_x: i32,
        dst_y: i32,
        dst_w: i32,
        dst_h: i32,
    ) {
        if icon.width == 0 || icon.height == 0 || dst_w <= 0 || dst_h <= 0 {
            return;
        }
        let sw = icon.width as f64;
        let sh = icon.height as f64;
        let max_sx = (icon.width - 1) as usize;
        let max_sy = (icon.height - 1) as usize;
        let iw = icon.width as usize;
        let bw_usize = bw as usize;

        let x0 = dst_x.max(0).min(bw);
        let y0 = dst_y.max(0).min(bh);
        let x1 = (dst_x + dst_w).max(0).min(bw);
        let y1 = (dst_y + dst_h).max(0).min(bh);

        for py in y0..y1 {
            let fy = ((py - dst_y) as f64 + 0.5) * sh / (dst_h as f64) - 0.5;
            let sy0 = fy.floor().clamp(0.0, max_sy as f64) as usize;
            let sy1 = (sy0 + 1).min(max_sy);
            let ty = (fy - sy0 as f64).clamp(0.0, 1.0);
            let wy0 = 1.0 - ty;
            let wy1 = ty;

            for px in x0..x1 {
                let fx = ((px - dst_x) as f64 + 0.5) * sw / (dst_w as f64) - 0.5;
                let sx0 = fx.floor().clamp(0.0, max_sx as f64) as usize;
                let sx1 = (sx0 + 1).min(max_sx);
                let tx = (fx - sx0 as f64).clamp(0.0, 1.0);
                let wx0 = 1.0 - tx;
                let wx1 = tx;

                let sample = |sx: usize, sy: usize| -> [f64; 4] {
                    let o = (sy * iw + sx) * 4;
                    [
                        icon.pixels[o] as f64,
                        icon.pixels[o + 1] as f64,
                        icon.pixels[o + 2] as f64,
                        icon.pixels[o + 3] as f64,
                    ]
                };
                let c00 = sample(sx0, sy0);
                let c10 = sample(sx1, sy0);
                let c01 = sample(sx0, sy1);
                let c11 = sample(sx1, sy1);

                let w00 = wx0 * wy0;
                let w10 = wx1 * wy0;
                let w01 = wx0 * wy1;
                let w11 = wx1 * wy1;

                let a = (c00[3] * w00 + c10[3] * w10 + c01[3] * w01 + c11[3] * w11)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                if a == 0 {
                    continue;
                }
                let r = (c00[0] * w00 + c10[0] * w10 + c01[0] * w01 + c11[0] * w11)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let g = (c00[1] * w00 + c10[1] * w10 + c01[1] * w01 + c11[1] * w11)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                let b = (c00[2] * w00 + c10[2] * w10 + c01[2] * w01 + c11[2] * w11)
                    .round()
                    .clamp(0.0, 255.0) as u8;

                let idx = py as usize * bw_usize + px as usize;
                buf[idx] = blend_pixel(buf[idx], r, g, b, a);
            }
        }
    }

    /// Minimal 5×7 monochrome bitmap glyphs for uppercase splash labels — zero OS font
    /// dependencies, identical crisp rendering on macOS, Windows, and minimal Linux installs.
    fn glyph_5x7(ch: char) -> [u8; 7] {
        match ch {
            'A' => [0x0e, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
            'D' => [0x1e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1e],
            'G' => [0x0e, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0f],
            'H' => [0x11, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
            'I' => [0x0e, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0e],
            'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1f],
            'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
            'O' => [0x0e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
            'P' => [0x1e, 0x11, 0x11, 0x1e, 0x10, 0x10, 0x10],
            'R' => [0x1e, 0x11, 0x11, 0x1e, 0x14, 0x12, 0x11],
            'S' => [0x0f, 0x10, 0x10, 0x0e, 0x01, 0x01, 0x1e],
            'T' => [0x1f, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
            'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
            '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x0c],
            _ => [0x00; 7],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_centered_text(
        buf: &mut [u32],
        bw: i32,
        bh: i32,
        text: &str,
        center_y: i32,
        pixel_scale: i32,
        letter_gap: i32,
        color: u32,
    ) {
        let count = text.chars().count() as i32;
        if count == 0 || pixel_scale <= 0 {
            return;
        }
        let char_w = 5 * pixel_scale;
        let char_h = 7 * pixel_scale;
        let total_w = count * char_w + (count - 1).max(0) * letter_gap;
        let start_x = (bw - total_w) / 2;
        let start_y = center_y - char_h / 2;

        for (i, ch) in text.chars().enumerate() {
            let glyph = glyph_5x7(ch);
            let gx = start_x + i as i32 * (char_w + letter_gap);
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..5 {
                    if (bits & (1 << (4 - col))) != 0 {
                        fill_rect(
                            buf,
                            bw,
                            bh,
                            gx + col * pixel_scale,
                            start_y + row as i32 * pixel_scale,
                            pixel_scale,
                            pixel_scale,
                            color,
                        );
                    }
                }
            }
        }
    }

    /// Renders the static dark-HUD splash screen into `buf` (`0x00RRGGBB`, row-major).
    pub(crate) fn render_splash(
        buf: &mut [u32],
        width: u32,
        height: u32,
        scale: f64,
        icon: Option<&RgbaImage>,
    ) {
        let bw = width as i32;
        let bh = height as i32;
        if bw <= 0 || bh <= 0 || buf.len() < (width as usize).saturating_mul(height as usize) {
            return;
        }
        let s = scale.clamp(0.5, 4.0);
        let px = |logical: f64| -> i32 { (logical * s).round().max(1.0) as i32 };

        // 1. Flat dark HUD background (#0a0f16)
        buf[..(width as usize * height as usize)].fill(pack_rgb(10, 15, 22));

        // 2. Subtle outer border (#1e3346)
        let border = (s.round() as i32).max(1);
        let border_color = pack_rgb(30, 51, 70);
        fill_rect(buf, bw, bh, 0, 0, bw, border, border_color);
        fill_rect(buf, bw, bh, 0, bh - border, bw, border, border_color);
        fill_rect(buf, bw, bh, 0, 0, border, bh, border_color);
        fill_rect(buf, bw, bh, bw - border, 0, border, bh, border_color);

        // 3. Four cyan HUD corner brackets (rgba(53, 214, 255, 0.35))
        let pad = px(14.0);
        let len = px(14.0);
        let thick = px(2.0);
        let (cr, cg, cb, ca) = (53, 214, 255, 90);
        // Top-left
        fill_rect_alpha(buf, bw, bh, pad, pad, len, thick, cr, cg, cb, ca);
        fill_rect_alpha(buf, bw, bh, pad, pad + thick, thick, len - thick, cr, cg, cb, ca);
        // Top-right
        fill_rect_alpha(buf, bw, bh, bw - pad - len, pad, len, thick, cr, cg, cb, ca);
        fill_rect_alpha(
            buf,
            bw,
            bh,
            bw - pad - thick,
            pad + thick,
            thick,
            len - thick,
            cr,
            cg,
            cb,
            ca,
        );
        // Bottom-left
        fill_rect_alpha(buf, bw, bh, pad, bh - pad - thick, len, thick, cr, cg, cb, ca);
        fill_rect_alpha(
            buf,
            bw,
            bh,
            pad,
            bh - pad - len,
            thick,
            len - thick,
            cr,
            cg,
            cb,
            ca,
        );
        // Bottom-right
        fill_rect_alpha(
            buf,
            bw,
            bh,
            bw - pad - len,
            bh - pad - thick,
            len,
            thick,
            cr,
            cg,
            cb,
            ca,
        );
        fill_rect_alpha(
            buf,
            bw,
            bh,
            bw - pad - thick,
            bh - pad - len,
            thick,
            len - thick,
            cr,
            cg,
            cb,
            ca,
        );

        // 4. Centered app emblem (static/icons/icon.png), scaled to ~84×84 logical px
        let icon_size = px(84.0).min(bw - pad * 4).min(bh / 2);
        let icon_x = (bw - icon_size) / 2;
        let icon_y = (bh as f64 * 0.16).round() as i32;
        if let Some(img) = icon {
            blit_icon_bilinear(buf, bw, bh, img, icon_x, icon_y, icon_size, icon_size);
        }

        // 5. Crisp pixel wordmark: GIT GRAPH STUDIO
        let title_scale = (s * 1.5).round().max(1.0) as i32;
        let title_gap = (title_scale * 2).max(2);
        let title_y = icon_y + icon_size + px(30.0);
        draw_centered_text(
            buf,
            bw,
            bh,
            "GIT GRAPH STUDIO",
            title_y,
            title_scale,
            title_gap,
            pack_rgb(216, 228, 239),
        );

        // 6. Static cyan accent bar
        let track_w = px(180.0).min(bw - pad * 4);
        let track_h = px(3.0);
        let track_x = (bw - track_w) / 2;
        let track_y = title_y + px(24.0);
        fill_rect(buf, bw, bh, track_x, track_y, track_w, track_h, pack_rgb(20, 32, 44));
        let accent_w = (track_w / 3).max(px(40.0)).min(track_w);
        let accent_x = (bw - accent_w) / 2;
        fill_rect(buf, bw, bh, accent_x, track_y, accent_w, track_h, pack_rgb(53, 214, 255));

        // 7. Subtle status caption
        let sub_scale = s.round().max(1.0) as i32;
        let sub_gap = (sub_scale * 2).max(2);
        let sub_y = track_y + px(24.0);
        draw_centered_text(
            buf,
            bw,
            bh,
            "LOADING...",
            sub_y,
            sub_scale,
            sub_gap,
            pack_rgb(100, 128, 154),
        );
    }

    fn paint_state(state: &mut SplashState) -> bool {
        if state._context.is_none() {
            match softbuffer::Context::new(state.window.clone()) {
                Ok(ctx) => state._context = Some(ctx),
                Err(err) => {
                    eprintln!("[boot] softbuffer context init failed: {err}");
                    return false;
                }
            }
        }
        if state.surface.is_none() {
            let Some(ctx) = state._context.as_ref() else {
                return false;
            };
            match softbuffer::Surface::new(ctx, state.window.clone()) {
                Ok(surface) => state.surface = Some(surface),
                Err(err) => {
                    eprintln!("[boot] softbuffer surface init failed: {err}");
                    return false;
                }
            }
        }

        let scale = state.window.scale_factor().unwrap_or(1.0).clamp(0.5, 4.0);
        let size = state.window.inner_size().ok();
        let (raw_w, raw_h) = match size {
            Some(s) if s.width > 0 && s.height > 0 => (s.width, s.height),
            _ => (
                (LOGICAL_W * scale).round().max(1.0) as u32,
                (LOGICAL_H * scale).round().max(1.0) as u32,
            ),
        };
        let w = raw_w.clamp(1, 4096);
        let h = raw_h.clamp(1, 4096);
        let (Some(nz_w), Some(nz_h)) = (NonZeroU32::new(w), NonZeroU32::new(h)) else {
            return false;
        };

        let Some(surface) = state.surface.as_mut() else {
            return false;
        };
        if let Err(err) = surface.resize(nz_w, nz_h) {
            eprintln!("[boot] softbuffer resize failed: {err}");
            return false;
        }
        let mut buffer = match surface.buffer_mut() {
            Ok(b) => b,
            Err(err) => {
                eprintln!("[boot] softbuffer buffer_mut failed: {err}");
                return false;
            }
        };
        render_splash(&mut buffer, w, h, scale, state.icon.as_ref());
        if let Err(err) = buffer.present() {
            eprintln!("[boot] softbuffer present failed: {err}");
            return false;
        }
        true
    }

    pub fn show_early(app: &tauri::AppHandle) {
        DISMISSED.store(false, Ordering::SeqCst);

        // Always arm the safety watchdog first so the main window can never stay hidden even
        // if splash creation fails or the frontend never emits `boot_ready`.
        let fallback_app = app.clone();
        std::thread::Builder::new()
            .name("ggs-splash-watchdog".to_owned())
            .spawn(move || {
                std::thread::sleep(FALLBACK_TIMEOUT);
                if !DISMISSED.load(Ordering::SeqCst) {
                    dismiss(&fallback_app);
                }
            })
            .ok();

        let splash = match tauri::Window::builder(app, SPLASH_LABEL)
            .title("Git Graph Studio")
            .inner_size(LOGICAL_W, LOGICAL_H)
            .center()
            .decorations(false)
            .resizable(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .visible(false)
            // No `background_color` here — on Windows it makes tao's WM_ERASEBKGND handler
            // FillRect the whole client with that color, and WM_PAINT is generated only after
            // every other message, i.e. after all the frame 0 blits below: the erase painted
            // over them and the splash showed as an empty dark rectangle (2026-11-30, the
            // Windows splash was black with no content). With no color set the class brush is
            // NULL, DefWindowProc erases nothing, and the blitted frame stays presented. The
            // frame 0 paint before `show()` already covers the pre-paint gap, so the window
            // never shows an unpainted surface.
            .build()
        {
            Ok(win) => win,
            Err(err) => {
                eprintln!("[boot] splash window creation failed: {err}");
                return;
            }
        };

        let mut state = SplashState {
            surface: None,
            _context: None,
            window: splash.clone(),
            icon: decode_png(ICON_PNG),
        };

        // Paint frame 0 before revealing so macOS & Wayland never show a blank frame, then
        // repaint once after `show()` — always, even when nothing changed: an erase or
        // invalidation the OS performed while showing must not leave a stale frame standing,
        // and the Resized/ScaleFactorChanged/Focused handlers below repaint for the same
        // reason (2026-11-30: a skip-when-identical guard here answered "nothing changed"
        // to exactly the repaints that were needed).
        let _ = paint_state(&mut state);
        let _ = state.window.show();
        let _ = paint_state(&mut state);

        // Re-present whenever the compositor resizes, rescales, or focuses the splash window
        // (essential for Wayland configure events, Linux tiling WMs, and multi-DPI setups).
        let app_for_events = app.clone();
        splash.on_window_event(move |event| {
            if DISMISSED.load(Ordering::SeqCst) {
                return;
            }
            if matches!(
                event,
                tauri::WindowEvent::Resized(_)
                    | tauri::WindowEvent::ScaleFactorChanged { .. }
                    | tauri::WindowEvent::Focused(true)
            ) {
                let _ = app_for_events.run_on_main_thread(|| {
                    if DISMISSED.load(Ordering::SeqCst) {
                        return;
                    }
                    SPLASH.with(|cell| {
                        if let Some(state) = cell.borrow_mut().as_mut() {
                            let _ = paint_state(state);
                        }
                    });
                });
            }
        });

        SPLASH.with(|cell| {
            if let Some(prev) = cell.borrow_mut().replace(state) {
                let win = prev.window;
                drop(prev.surface);
                drop(prev._context);
                let _ = win.destroy();
            }
        });
    }

    pub fn dismiss(app: &tauri::AppHandle) {
        if DISMISSED.swap(true, Ordering::SeqCst) {
            return;
        }
        let app_clone = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Some(window) = app_clone.get_webview_window("main") {
                let _ = window.show();
                let _ = window.set_focus();
            }
            SPLASH.with(|cell| {
                if let Some(state) = cell.borrow_mut().take() {
                    // Drop `softbuffer` surface & context before destroying the native window.
                    let SplashState {
                        surface,
                        _context,
                        window,
                        ..
                    } = state;
                    drop(surface);
                    drop(_context);
                    let _ = window.destroy();
                }
            });
        });
    }
}

/// The main window's liveness watcher (2026-10-27, the gray-window hang): two failure
/// modes together leave the desktop window a gray rectangle the only way out of which is
/// killing the process.
///
///  * The WebView2 renderer process dies — long-running sessions, memory exhaustion —
///    and wry (0.57) never subscribes `ICoreWebView2::ProcessFailed`: nothing notices,
///    nothing recovers, the page is gray forever.
///  * The close is entirely the page's to perform: Tauri's manager prevents the native
///    close the moment a `tauri://close-requested` JS listener exists
///    (`if window.has_js_listener(..) { api.prevent_close(); }` — tauri 2.12's
///    manager/window.rs) and the JS wrapper then drives the destroy itself. A dead page
///    can run neither half, so the X button does nothing, ever.
///
/// The watcher answers both. The sweep thread probes the page on a period — the page
/// answers through the `webview_beat` command — and two consecutive silent probes reload
/// the window (the only recovery a crashed renderer allows; §17's never-reload invariant
/// covers show/hide, and a page that answers nothing has no state left to keep). And
/// every close request must be acked (`window_close_ack`, the handler's first statement
/// in boot.ts, before any await) within a short grace; an unacked request means the page
/// cannot run the handler at all, and Rust performs the close itself — hiding the window
/// when remote sessions still ride the instance (the page policy's own move), destroying
/// it otherwise.
const PROBE_PERIOD: Duration = Duration::from_secs(20);
/// One probe's deadline: a period plus slack — a healthy page answers in milliseconds, so
/// an expired probe means the page could not run the answer, not that it was slow.
const PROBE_DEADLINE: Duration = Duration::from_secs(21);
/// The grace an unacked close request waits before Rust performs the close itself.
const CLOSE_GRACE: Duration = Duration::from_secs(4);
/// Reloads with no answered probe in between before the sweep stands down: a page that
/// dies before its first beat would otherwise be reloaded forever.
const MAX_RELOAD_STRIKES: u32 = 5;
/// The probe script, eval'd into the main window's page: the workbench's own hook
/// (`__ggsAliveProbe`, main.ts) when present, Tauri's injected IPC bridge on any other
/// page this webview shows (the dev harness), and nothing to execute at all where the
/// renderer itself is gone — which is exactly the silence the sweep judges.
const PROBE_JS: &str = "window.__ggsAliveProbe?window.__ggsAliveProbe():window.__TAURI_INTERNALS__&&window.__TAURI_INTERNALS__.invoke('webview_beat')";

/// What one sweep tick decided to do.
#[derive(Debug, PartialEq, Eq)]
enum TickAction {
    /// The in-flight probe still has time on its deadline; nothing to do.
    Wait,
    /// No probe is in flight (or the previous one just expired): eval one into the page.
    Probe,
    /// Two consecutive probes went unanswered: the page is dead or hung — reload it.
    Reload,
}

/// The liveness state machine the sweep thread drives. Pure bookkeeping — the actions are
/// the caller's to perform, so the tests drive this with a synthetic clock.
#[derive(Default)]
struct Liveness {
    probe_issued: Option<Instant>,
    misses: u32,
    reload_strikes: u32,
    exhausted: bool,
}

impl Liveness {
    fn tick(&mut self, now: Instant) -> TickAction {
        if self.exhausted {
            return TickAction::Wait;
        }
        if let Some(issued) = self.probe_issued {
            if now.duration_since(issued) < PROBE_DEADLINE {
                return TickAction::Wait;
            }
            self.misses += 1;
            self.probe_issued = None;
            // Two consecutive misses, not one: a single silent probe is also what a
            // machine that slept through its deadline looks like on wake, and the probe
            // issued after the wake is answered by the very same healthy page.
            if self.misses >= 2 {
                self.misses = 0;
                self.reload_strikes += 1;
                self.exhausted = self.reload_strikes >= MAX_RELOAD_STRIKES;
                return TickAction::Reload;
            }
        }
        self.probe_issued = Some(now);
        TickAction::Probe
    }

    /// The page proved itself alive: the in-flight probe is answered, and the misses and
    /// the reload strikes all start over.
    fn beat(&mut self) {
        self.probe_issued = None;
        self.misses = 0;
        self.reload_strikes = 0;
    }

    /// The sweep cannot judge the page this tick — devtools paused on a breakpoint, a
    /// hidden window on macOS (App Nap stalls injected tasks exactly like page timers).
    /// The clock starts over rather than charging the silence to the page.
    fn hold(&mut self) {
        self.probe_issued = None;
        self.misses = 0;
    }
}

/// The close-request bookkeeping behind the atomics: generations of requests, each
/// satisfied by an ack that proves the page alive (the handlers for queued close events
/// run back to back, so one ack covers every request already delivered, and none
/// delivered after it).
fn ack_next(acked: u64, requested: u64) -> u64 {
    acked.max(requested)
}
fn ack_covers(acked: u64, generation: u64) -> bool {
    acked >= generation
}

static LIVENESS: Mutex<Liveness> = Mutex::new(Liveness {
    probe_issued: None,
    misses: 0,
    reload_strikes: 0,
    exhausted: false,
});
static CLOSE_REQUESTED: AtomicU64 = AtomicU64::new(0);
static CLOSE_ACKED: AtomicU64 = AtomicU64::new(0);

fn with_liveness<R>(apply: impl FnOnce(&mut Liveness) -> R) -> R {
    let mut guard = LIVENESS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    apply(&mut guard)
}

/// The run loop's word that the main window's close was requested: starts the grace
/// watchdog that performs the close the page cannot (see the section comment above).
pub fn note_close_requested(app: tauri::AppHandle) {
    let generation = CLOSE_REQUESTED.fetch_add(1, Ordering::Relaxed) + 1;
    std::thread::Builder::new()
        .name("ggs-close-watchdog".to_owned())
        .spawn(move || {
            std::thread::sleep(CLOSE_GRACE);
            if ack_covers(CLOSE_ACKED.load(Ordering::Relaxed), generation) {
                return;
            }
            use tauri::Manager;
            let Some(window) = app.get_webview_window("main") else {
                return;
            };
            // The page policy's own move when remote sessions ride the instance
            // (boot.ts's handler): hide, keep the instance alive — the sweep reloads the
            // hidden dead page back to life on platforms that probe hidden windows.
            if crate::remote_host::session_count() > 0 || crate::remote_host::remote_host_only() {
                eprintln!(
                    "[webview] a close request went unacked for {CLOSE_GRACE:?} — the page is dead or hung; hiding the window for its remote sessions"
                );
                let _ = crate::remote_host::remote_host_hide_main(app.clone());
                return;
            }
            eprintln!(
                "[webview] a close request went unacked for {CLOSE_GRACE:?} — the page is dead or hung; destroying the window"
            );
            let _ = window.destroy();
        })
        .expect("the close watchdog thread starts");
}

/// The close handler's first word from the page (boot.ts), before any await: proof the
/// page is alive and handling the request, which stands the watchdog down.
#[tauri::command]
pub fn window_close_ack() {
    let acked = ack_next(
        CLOSE_ACKED.load(Ordering::Relaxed),
        CLOSE_REQUESTED.load(Ordering::Relaxed),
    );
    CLOSE_ACKED.store(acked, Ordering::Relaxed);
}

/// The page's answer to a liveness probe (or any other proof of life it cares to send).
#[tauri::command]
pub fn webview_beat() {
    with_liveness(|state| state.beat());
}

/// The sweep thread, started once from the composition root's setup. One probe per
/// period into the main window's page; the reload decision is the state machine's.
pub fn start_liveness_sweep(app: tauri::AppHandle) {
    std::thread::Builder::new()
        .name("ggs-webview-liveness".to_owned())
        .spawn(move || loop {
            std::thread::sleep(PROBE_PERIOD);
            use tauri::Manager;
            let Some(window) = app.get_webview_window("main") else {
                continue;
            };
            // Devtools paused on a breakpoint freezes the page's scripts on purpose; a
            // hidden window on macOS is napped (WKWebView suspends it) and App Nap
            // stalls injected tasks exactly like the page timers window.rs documents
            // elsewhere. Silence proves nothing in either case.
            if window.is_devtools_open()
                || (cfg!(target_os = "macos") && !window.is_visible().unwrap_or(true))
            {
                with_liveness(|state| state.hold());
                continue;
            }
            match with_liveness(|state| state.tick(Instant::now())) {
                TickAction::Wait => {}
                TickAction::Probe => {
                    let _ = window.eval(PROBE_JS);
                }
                TickAction::Reload => {
                    eprintln!(
                        "[webview] the main window's page answered no liveness probe — reloading it (a dead renderer stays gray otherwise)"
                    );
                    let _ = window.reload();
                }
            }
        })
        .expect("the webview liveness sweep thread starts");
}

/// Lets the webview keep the app's assets between launches. Tauri serves every asset
/// from the binary with no caching headers, so each launch fetches, parses and compiles
/// the workbench, CodeMirror and the graph view's bundle afresh. With `no-cache` plus a
/// content ETag, every request still reaches this handler (an in-process round trip),
/// but an unchanged asset is answered 304 without its body: the browser reuses its
/// copy and, for a script, the bytecode it compiled from it on an earlier launch. An
/// upgraded asset changes its ETag and is fetched whole, so nothing stale ever runs.
pub fn revalidate_assets(
    request: tauri::http::Request<Vec<u8>>,
    response: &mut tauri::http::Response<std::borrow::Cow<'static, [u8]>>,
) {
    use std::borrow::Cow;
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};
    use std::sync::{Mutex, OnceLock};
    use tauri::http::{header, StatusCode};
    if response.status() != StatusCode::OK {
        return;
    }
    let etag = match response.body() {
        Cow::Borrowed(bytes) => {
            static CACHE: OnceLock<Mutex<HashMap<(usize, usize), String>>> = OnceLock::new();
            let key = (bytes.as_ptr() as usize, bytes.len());
            let mut cache = CACHE
                .get_or_init(|| Mutex::new(HashMap::new()))
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            cache
                .entry(key)
                .or_insert_with(|| {
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    bytes.hash(&mut hasher);
                    format!("\"{:016x}\"", hasher.finish())
                })
                .clone()
        }
        Cow::Owned(bytes) => {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            bytes.as_slice().hash(&mut hasher);
            format!("\"{:016x}\"", hasher.finish())
        }
    };
    let unchanged = request
        .headers()
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|tag| tag.trim() == etag));
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache"),
    );
    if let Ok(value) = header::HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, value);
    }
    if unchanged {
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        *response.body_mut() = std::borrow::Cow::Borrowed(&[]);
    }
}

#[cfg(not(target_os = "linux"))]
pub fn apply_webkit_compat() {}

/// The `linuxDmabuf` setting as written by the Settings form; anything the
/// form does not produce (missing file, bad JSON, unknown value) is `auto`.
#[cfg(target_os = "linux")]
fn linux_dmabuf_mode(settings: Option<&str>) -> String {
    settings
        .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .and_then(|value| {
            value
                .get("linuxDmabuf")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "auto".to_owned())
}

/// `auto` disables DMABUF only on NVIDIA-driver machines; `disable` always;
/// `keep` (and any unknown value) never.
#[cfg(target_os = "linux")]
fn should_disable_dmabuf(mode: &str, nvidia_driver: bool) -> bool {
    match mode {
        "disable" => true,
        "auto" => nvidia_driver,
        _ => false,
    }
}

/// WebKitGTK's DMABUF renderer fails on machines whose X server runs on the
/// NVIDIA proprietary driver: GBM falls back from the broken EGL-GBM image
/// allocation to KMS dumb buffers, which a render node cannot create
/// (EACCES), leaving the window black. Like RustDesk's
/// `allow-always-software-render` option, the behaviour is driven by a user
/// setting (`linuxDmabuf` in `~/.ggs/settings.json`, taking effect on the
/// next launch): `auto` disables DMABUF only when the NVIDIA driver is
/// detected, `disable` always disables it, `keep` never touches it. An
/// environment variable set by the user always wins over everything.
#[cfg(target_os = "linux")]
pub fn apply_webkit_compat() {
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_some()
        || std::env::var_os("EGL_VENDOR_LIBRARY_FILENAMES").is_some()
    {
        return;
    }
    // The `~/.ggs` layout — `GGS_HOME` relocation included — is computed in exactly
    // one place, ggs_base::paths; `mod desktop`'s same-named helper is its Windows-gated
    // wrapper, unreachable (and unneeded) from this linux-only function.
    let settings_text =
        std::fs::read_to_string(ggs_base::paths::settings_file().unwrap_or_default()).ok();
    let mode = linux_dmabuf_mode(settings_text.as_deref());
    let nvidia = std::path::Path::new("/proc/driver/nvidia/version").exists();
    if should_disable_dmabuf(&mode, nvidia) {
        // Must run before the webview picks its renderer; we are first in
        // `run`, so no threads have spawned yet.
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod webkit_compat_tests {
    use super::{linux_dmabuf_mode, should_disable_dmabuf};

    #[test]
    fn mode_falls_back_to_auto() {
        assert_eq!(linux_dmabuf_mode(None), "auto");
        assert_eq!(linux_dmabuf_mode(Some("not json")), "auto");
        assert_eq!(linux_dmabuf_mode(Some("{}")), "auto");
        assert_eq!(
            linux_dmabuf_mode(Some(r#"{"linuxDmabuf":"disable"}"#)),
            "disable"
        );
        assert_eq!(linux_dmabuf_mode(Some(r#"{"linuxDmabuf":42}"#)), "auto");
    }

    #[test]
    fn auto_disables_only_on_nvidia() {
        assert!(should_disable_dmabuf("auto", true));
        assert!(!should_disable_dmabuf("auto", false));
        assert!(should_disable_dmabuf("disable", false));
        assert!(!should_disable_dmabuf("keep", true));
    }
}

#[cfg(test)]
mod liveness_tests {
    use super::{ack_covers, ack_next, Liveness, TickAction, MAX_RELOAD_STRIKES};
    use std::time::{Duration, Instant};

    /// The synthetic clock: `at(n)` is n seconds past the sweep's epoch.
    fn at(seconds: u64) -> Instant {
        Instant::now() + Duration::from_secs(seconds)
    }

    #[test]
    fn a_probe_waits_out_its_deadline() {
        let mut state = Liveness::default();
        assert_eq!(state.tick(at(0)), TickAction::Probe);
        assert_eq!(state.tick(at(19)), TickAction::Wait);
    }

    #[test]
    fn two_silent_probes_reload_but_one_does_not() {
        let mut state = Liveness::default();
        assert_eq!(state.tick(at(0)), TickAction::Probe);
        // The first expiry only re-probes: one silent probe is also what a machine that
        // slept through its deadline looks like on wake, and the re-probe is answered.
        assert_eq!(state.tick(at(21)), TickAction::Probe);
        assert_eq!(state.tick(at(42)), TickAction::Reload);
    }

    #[test]
    fn a_late_beat_resets_the_misses() {
        let mut state = Liveness::default();
        state.tick(at(0));
        state.tick(at(21)); // miss 1, re-probe issued
        state.beat();
        // The next tick starts a fresh probe, not a reload.
        assert_eq!(state.tick(at(42)), TickAction::Probe);
        assert_eq!(state.tick(at(63)), TickAction::Probe);
    }

    #[test]
    fn the_sweep_stands_down_after_reload_strikes_without_a_single_beat() {
        let mut state = Liveness::default();
        for round in 0..MAX_RELOAD_STRIKES {
            let base = u64::from(round) * 60;
            state.tick(at(base));
            state.tick(at(base + 21));
            assert_eq!(state.tick(at(base + 42)), TickAction::Reload);
        }
        assert_eq!(state.tick(at(600)), TickAction::Wait);
    }

    #[test]
    fn a_beat_between_reloads_resets_the_strikes() {
        let mut state = Liveness::default();
        for _ in 0..(MAX_RELOAD_STRIKES + 1) {
            state.tick(at(0));
            state.tick(at(21));
            assert_eq!(state.tick(at(42)), TickAction::Reload);
            state.beat(); // the reloaded page answered its first probe
        }
        // Never exhausted: every reload was followed by proof the new page lives.
        assert_eq!(state.tick(at(1200)), TickAction::Probe);
    }

    #[test]
    fn an_ack_covers_every_request_delivered_before_it_and_none_after() {
        let mut acked = 0;
        let first = 1u64;
        assert!(!ack_covers(acked, first));
        acked = ack_next(acked, first);
        assert!(ack_covers(acked, first));
        // A second click queued behind the first: the handlers run back to back, so the
        // single ack (the page is alive) satisfies both.
        let second = 2u64;
        assert!(!ack_covers(acked, second));
        acked = ack_next(acked, second);
        assert!(ack_covers(acked, second));
        assert!(ack_covers(acked, first)); // the older generation stays satisfied
    }
}

#[cfg(test)]
mod asset_cache_tests {
    use super::*;
    use std::borrow::Cow;
    use tauri::http::{header, Request, Response, StatusCode};

    fn asset(body: &'static [u8]) -> Response<Cow<'static, [u8]>> {
        Response::builder()
            .status(200)
            .body(Cow::Borrowed(body))
            .unwrap()
    }

    #[test]
    fn an_unchanged_asset_is_answered_304_and_a_changed_one_whole() {
        let body: &[u8] = b"console.log('workbench')";
        let mut first = asset(body);
        revalidate_assets(Request::builder().body(Vec::new()).unwrap(), &mut first);
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(first.headers()[header::CACHE_CONTROL], "no-cache");
        let etag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
        assert!(etag.starts_with('"') && etag.ends_with('"'));

        let revalidate = || {
            Request::builder()
                .header(header::IF_NONE_MATCH, &etag)
                .body(Vec::new())
                .unwrap()
        };
        let mut same = asset(body);
        revalidate_assets(revalidate(), &mut same);
        assert_eq!(same.status(), StatusCode::NOT_MODIFIED);
        assert!(same.body().is_empty());

        let mut changed = asset(b"console.log('workbench v2')");
        revalidate_assets(revalidate(), &mut changed);
        assert_eq!(changed.status(), StatusCode::OK);
        assert_ne!(changed.headers()[header::ETAG], etag.as_str());
        assert!(!changed.body().is_empty());

        // An error response is left alone.
        let mut missing = Response::builder()
            .status(404)
            .body(Cow::Borrowed(&b""[..]))
            .unwrap();
        revalidate_assets(revalidate(), &mut missing);
        assert!(missing.headers().get(header::ETAG).is_none());
    }
}

#[cfg(test)]
mod boot_splash_tests {
    use super::boot_splash;

    #[test]
    fn embedded_icon_decodes_and_renders_cleanly_across_scales() {
        const ICON_PNG: &[u8] = include_bytes!("../../static/icons/icon.png");
        let icon = boot_splash::decode_png(ICON_PNG).expect("icon.png must decode");
        assert!(icon.width > 0 && icon.height > 0);
        assert_eq!(icon.pixels.len(), (icon.width * icon.height * 4) as usize);

        for (w, h, scale) in [(460u32, 280u32, 1.0), (920u32, 560u32, 2.0)] {
            let mut buf = vec![0u32; (w * h) as usize];
            boot_splash::render_splash(&mut buf, w, h, scale, Some(&icon));
            // Outer border is drawn at (0, 0) as #1e3346.
            assert_eq!(buf[0], 0x001e3346);
            // Interior contains more than just background & border (icon, text, cyan bar).
            let distinct: std::collections::HashSet<u32> = buf.iter().copied().collect();
            assert!(
                distinct.len() > 8,
                "expected rich splash pixels, got {}",
                distinct.len()
            );
        }
    }
}

/// The vendored wry's `window.ipc` patch must survive a vendor refresh: wry injects
/// the property into EVERY frame as frozen and non-configurable, and any extension
/// page whose bundle declares a top-level `var ipc` under strict mode then dies whole
/// (Antigravity's main.js — "Cannot assign to read only property 'ipc'", the panel
/// showing "Couldn't load this view"). Each per-backend injection carries the
/// `writable: true, configurable: true` pair; this drift test fails the build when a
/// refresh of `vendor/wry` loses one.
#[cfg(test)]
mod wry_ipc_patch_drift_tests {
    fn injection(rel: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("vendor/wry/src")
            .join(rel);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
    }

    #[test]
    fn window_ipc_stays_writable_and_configurable_on_every_backend() {
        let backends = [
            ("webview2/mod.rs", "window.chrome.webview.postMessage"),
            ("webkitgtk/mod.rs", "webkit.messageHandlers['ipc'].postMessage"),
            ("wkwebview/mod.rs", "webkit.messageHandlers.ipc.postMessage"),
        ];
        for (rel, post_message) in backends {
            let source = injection(rel);
            let defined: Vec<&str> = source
                .lines()
                .filter(|line| line.contains("defineProperty(window, 'ipc'"))
                .collect();
            assert_eq!(
                defined.len(),
                1,
                "{rel}: expected exactly one window.ipc injection"
            );
            assert!(
                defined[0].contains(post_message),
                "{rel}: the injection lost its postMessage bridge"
            );
            assert!(
                defined[0].contains("writable: true"),
                "{rel}: the injected window.ipc is read-only again — a page declaring a \
                 top-level `var ipc` under strict mode crashes (the Antigravity panel)"
            );
            assert!(
                defined[0].contains("configurable: true"),
                "{rel}: the injected window.ipc cannot be redefined again"
            );
        }
    }
}
