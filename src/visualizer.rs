//! Audio-reactive terminal visualizers ported from Cliamp's `ui` package.
//!
//! The audio comes from a `parec` child process reading the monitor of the
//! default PulseAudio/PipeWire sink. FFT and rendering are pure Rust; the
//! visualizer only builds terminal cells, so ratatui/Alacritty draw them.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

pub const MODE_NAMES: [&str; 33] = [
    "Bars",
    "BarsDot",
    "ClassicPeak",
    "Columns",
    "Wave",
    "Scope",
    "Retro",
    "Mirror",
    "Pulse",
    "Stereo",
    "Rain",
    "Bricks",
    "Scatter",
    "Matrix",
    "Binary",
    "Sakura",
    "Bubbles",
    "Firework",
    "Heartbeat",
    "ClassicLED",
    "BarsOutline",
    "Flame",
    "Logo",
    "Terrain",
    "Butterfly",
    "Ascii",
    "Firefly",
    "Mosaic",
    "Sand",
    "Geyser",
    "RedSector",
    "YinYang",
    "Ethereal",
];

const SAMPLE_RATE: f64 = 48_000.0;
const ANALYZE_EVERY: Duration = Duration::from_millis(33);
const RING_FRAMES: usize = 8192;
const DEFAULT_BANDS: usize = 10;
const PEAK_BANDS: usize = 64;
const FFT_SMALL: usize = 2048;
const FFT_LARGE: usize = 4096;

const BAR_BLOCKS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
const PEAK_GLYPHS: [char; 4] = ['⎺', '⎻', '⎼', '⎽'];
const BRAILLE_BITS: [[u32; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];

/* 5x7 pixel bitmaps for C, L, I, A, M and P; bit 4 is the leftmost pixel. */
const LOGO_GLYPHS: [[u8; 7]; 6] = [
    [0x0E, 0x10, 0x10, 0x10, 0x10, 0x10, 0x0E],
    [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
    [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x1F],
    [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
    [0x11, 0x1B, 0x15, 0x11, 0x11, 0x11, 0x11],
    [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
];
const LOGO_LETTER_W: usize = 5;
const LOGO_LETTER_H: usize = 7;
const LOGO_LETTERS: usize = 6;
const LOGO_GAP: usize = 2;
const LOGO_TOTAL_W: usize = LOGO_LETTERS * LOGO_LETTER_W + (LOGO_LETTERS - 1) * LOGO_GAP;

const MATRIX_CHARS: [char; 41] = [
    'ｦ', 'ｧ', 'ｨ', 'ｩ', 'ｪ', 'ｫ', 'ｬ', 'ｭ', 'ｮ', 'ｯ', 'ｰ', 'ｱ', 'ｲ', 'ｳ', 'ｴ', 'ｵ', 'ｶ', 'ｷ', 'ｸ',
    'ｹ', 'ｺ', 'ｻ', 'ｼ', 'ｽ', 'ｾ', 'ｿ', 'ﾀ', 'ﾁ', 'ﾂ', 'ﾃ', 'ﾄ', '0', '1', '2', '3', '4', '5', '6',
    '7', '8', '9',
];

/* Cherry blossom silhouettes as (row, col) dot offsets: three large, three
 * medium and three small petals, exactly as cliamp draws them. */
const SAKURA_SHAPES: [&[(i64, i64)]; 9] = [
    &[(0, 1), (1, 0), (1, 1), (1, 2), (2, 0), (2, 1)],
    &[(0, 1), (1, 0), (1, 1), (1, 2), (2, 1), (2, 2)],
    &[(0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (2, 1)],
    &[(0, 1), (1, 0), (1, 1), (2, 0)],
    &[(0, 0), (1, 0), (1, 1), (2, 1)],
    &[(0, 0), (0, 1), (1, 1), (2, 1)],
    &[(0, 0), (1, 1)],
    &[(0, 1), (1, 0)],
    &[(0, 0), (0, 1), (1, 0)],
];

fn braille(mask: u32) -> char {
    char::from_u32(0x2800 | (mask & 0xff)).unwrap_or('⠄')
}

fn spec_tag(norm: f64) -> u8 {
    if norm >= 0.6 {
        3
    } else if norm >= 0.3 {
        2
    } else {
        1
    }
}

fn frac_block(level: f64, bottom: f64, top: f64) -> char {
    if level >= top {
        '█'
    } else if level > bottom {
        let frac = (level - bottom) / (top - bottom);
        BAR_BLOCKS[(frac * 8.0).round().clamp(0.0, 8.0) as usize]
    } else {
        ' '
    }
}

fn ease_toward(cur: f64, target: f64, rise: f64, fall: f64, dt: f64) -> f64 {
    let rate = if target > cur { rise } else { fall };
    cur + (target - cur) * (1.0 - (-rate * dt).exp())
}

/* The three spectrum tiers stay named ANSI colors so the terminal theme (and
 * therefore the Omarchy theme) decides what they actually look like, exactly
 * like the rest of the UI. Tier one is the accent; the warm tiers keep the
 * cliamp spectrum shape without pinning any RGB value. */
fn tier_colors(accent: Color) -> [Color; 3] {
    [accent, Color::LightYellow, Color::LightRed]
}

// ---------------------------------------------------------------------------
// Audio tap
// ---------------------------------------------------------------------------

struct Ring {
    buf: Vec<f32>,
    write: usize,
    filled: usize,
}

impl Ring {
    fn new() -> Self {
        Self {
            buf: vec![0.0; RING_FRAMES * 2],
            write: 0,
            filled: 0,
        }
    }

    fn push(&mut self, data: &[f32]) {
        let n = self.buf.len();
        if data.len() >= n {
            self.buf.copy_from_slice(&data[data.len() - n..]);
            self.write = 0;
            self.filled = n;
            return;
        }
        let first = (n - self.write).min(data.len());
        self.buf[self.write..self.write + first].copy_from_slice(&data[..first]);
        if data.len() > first {
            self.buf[..data.len() - first].copy_from_slice(&data[first..]);
        }
        self.write = (self.write + data.len()) % n;
        self.filled = (self.filled + data.len()).min(n);
    }

    fn latest(&self, frames: usize) -> Vec<[f64; 2]> {
        let count = frames.min(self.filled / 2);
        if count == 0 {
            return Vec::new();
        }
        let n = self.buf.len();
        let start = (self.write + n - count * 2) % n;
        (0..count)
            .map(|i| {
                let l = self.buf[(start + i * 2) % n] as f64;
                let r = self.buf[(start + i * 2 + 1) % n] as f64;
                [l, r]
            })
            .collect()
    }
}

struct AudioTap {
    ring: Arc<Mutex<Ring>>,
    stop: Arc<AtomicBool>,
    child: Option<Child>,
    thread: Option<JoinHandle<()>>,
    pub available: bool,
    pub device: String,
}

impl AudioTap {
    fn start() -> Self {
        let mut tap = Self {
            ring: Arc::new(Mutex::new(Ring::new())),
            stop: Arc::new(AtomicBool::new(false)),
            child: None,
            thread: None,
            available: false,
            device: String::new(),
        };

        let sink = Command::new("pactl")
            .arg("get-default-sink")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty());
        let Some(sink) = sink else { return tap };

        let device = format!("{sink}.monitor");
        let child = Command::new("parec")
            .args([
                "--device",
                &device,
                "--format=float32le",
                "--rate=48000",
                "--channels=2",
                "--latency-msec=20",
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn();
        let Ok(mut child) = child else { return tap };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            return tap;
        };

        let ring = Arc::clone(&tap.ring);
        let stop = Arc::clone(&tap.stop);
        tap.thread = Some(thread::spawn(move || {
            let mut reader = stdout;
            let mut bytes = [0u8; 32768];
            while !stop.load(Ordering::Relaxed) {
                match reader.read(&mut bytes) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk: Vec<f32> = bytes[..n / 4]
                            .chunks_exact(4)
                            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                            .collect();
                        if let Ok(mut r) = ring.lock() {
                            r.push(&chunk);
                        }
                    }
                }
            }
        }));
        tap.child = Some(child);
        tap.device = device;
        tap.available = true;
        tap
    }

    fn samples(&self, frames: usize) -> Vec<[f64; 2]> {
        self.ring
            .lock()
            .map(|r| r.latest(frames))
            .unwrap_or_default()
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.child = None;
        self.available = false;
    }
}

impl Drop for AudioTap {
    fn drop(&mut self) {
        self.stop();
    }
}

fn synthetic(frames: usize, phase: f64, seed: &mut u64) -> Vec<[f64; 2]> {
    let mut out = Vec::with_capacity(frames);
    for i in 0..frames {
        let t = phase + i as f64 / SAMPLE_RATE;
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let noise = ((*seed >> 33) as f64 / 9.0e9 - 0.5) * 0.12;
        let beat = (t * 2.0 * std::f64::consts::PI * 1.8)
            .sin()
            .max(0.0)
            .powi(4);
        let l = 0.18 * (t * 220.0 * std::f64::consts::PI * 2.0).sin()
            + 0.14 * (t * 440.0 * std::f64::consts::PI * 2.0).sin()
            + beat * 0.4
            + noise;
        let r = 0.18 * (t * 330.0 * std::f64::consts::PI * 2.0).sin()
            + 0.12 * (t * 660.0 * std::f64::consts::PI * 2.0).sin()
            + beat * 0.4
            + noise;
        out.push([l, r]);
    }
    out
}

// ---------------------------------------------------------------------------
// FFT and spectrum analysis (ported from Cliamp's ui/fft.go + vis_analyze.go)
// ---------------------------------------------------------------------------

struct Spectrum {
    twiddles: Vec<(f64, f64)>,
    window: Vec<f64>,
    prev: Vec<f64>,
    edges: Vec<f64>,
}

impl Spectrum {
    fn new(size: usize, bands: usize) -> Self {
        let half = size / 2;
        let twiddles = (0..half)
            .map(|k| {
                let a = -2.0 * std::f64::consts::PI * k as f64 / size as f64;
                (a.cos(), a.sin())
            })
            .collect();
        let window = (0..size)
            .map(|i| {
                0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 / (size - 1) as f64).cos())
            })
            .collect();
        Self {
            twiddles,
            window,
            prev: vec![0.0; bands],
            edges: build_edges(bands),
        }
    }

    fn analyze(&mut self, samples: &[f64], out: &mut [f64]) {
        let size = self.window.len();
        let half = size / 2;
        let mut re = vec![0.0; size];
        let mut im = vec![0.0; size];
        let have = samples.len().min(size);
        let silent = samples.iter().all(|s| s.abs() < 1e-5);
        if silent {
            for (b, v) in out.iter_mut().enumerate() {
                *v = self.prev[b] * 0.8;
                self.prev[b] = *v;
            }
            return;
        }
        for i in 0..have {
            re[i] = samples[i] * self.window[i];
        }
        fft(&mut re, &mut im, &self.twiddles);

        let mut power = vec![0.0; half];
        power[0] = 0.0;
        for i in 1..half {
            power[i] = re[i] * re[i] + im[i] * im[i];
        }
        let bin_hz = SAMPLE_RATE / size as f64;
        for (b, value) in out.iter_mut().enumerate() {
            let lo = self.edges[b] / bin_hz;
            let hi = self.edges[b + 1] / bin_hz;
            let sum = average_range(&power, lo, hi);
            let raw = if sum > 0.0 {
                ((10.0 * sum.log10() + 10.0) / 50.0).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let prev = self.prev[b];
            *value = if raw > prev {
                raw * 0.6 + prev * 0.4
            } else {
                raw * 0.25 + prev * 0.75
            };
            self.prev[b] = *value;
        }
    }

    fn decay(&mut self, out: &mut [f64]) {
        for (b, v) in out.iter_mut().enumerate() {
            *v = self.prev[b] * 0.8;
            self.prev[b] = *v;
        }
    }
}

fn build_edges(count: usize) -> Vec<f64> {
    const ANCHORS: [f64; 11] = [
        20.0, 100.0, 200.0, 400.0, 800.0, 1600.0, 3200.0, 6400.0, 12800.0, 16000.0, 20000.0,
    ];
    let mut edges = Vec::with_capacity(count + 1);
    let last = ANCHORS.len() - 1;
    for i in 0..=count {
        let num = i * last;
        let idx = num / count;
        if idx >= last {
            edges.push(ANCHORS[last]);
        } else if num % count == 0 {
            edges.push(ANCHORS[idx]);
        } else {
            let frac = (num % count) as f64 / count as f64;
            edges.push(
                10f64.powf(ANCHORS[idx].log10() * (1.0 - frac) + ANCHORS[idx + 1].log10() * frac),
            );
        }
    }
    edges
}

fn sample_linear(values: &[f64], pos: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let last = (values.len() - 1) as f64;
    let pos = pos.clamp(0.0, last);
    let i = pos as usize;
    if i >= values.len() - 1 {
        return values[values.len() - 1];
    }
    let frac = pos - i as f64;
    values[i] * (1.0 - frac) + values[i + 1] * frac
}

fn average_range(values: &[f64], lo: f64, hi: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let last = (values.len() - 1) as f64;
    let lo = lo.clamp(1.0, last);
    let hi = hi.clamp(lo, last);
    let span = hi - lo;
    if span <= 0.0 {
        return sample_linear(values, lo);
    }
    let samples = (span * 2.0).ceil().clamp(4.0, 32.0) as usize;
    let mut sum = 0.0;
    for i in 0..samples {
        let t = (i as f64 + 0.5) / samples as f64;
        sum += sample_linear(values, lo + t * span);
    }
    sum / samples as f64
}

fn fft(re: &mut [f64], im: &mut [f64], tw: &[(f64, f64)]) {
    let n = re.len();
    if n < 2 {
        return;
    }
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut size = 2usize;
    while size <= n {
        let half = size >> 1;
        let step = n / size;
        for start in (0..n).step_by(size) {
            for k in 0..half {
                let (wr, wi) = tw[k * step];
                let tr = wr * re[start + k + half] - wi * im[start + k + half];
                let ti = wr * im[start + k + half] + wi * re[start + k + half];
                let ur = re[start + k];
                let ui = im[start + k];
                re[start + k] = ur + tr;
                im[start + k] = ui + ti;
                re[start + k + half] = ur - tr;
                im[start + k + half] = ui - ti;
            }
        }
        size <<= 1;
    }
}

// ---------------------------------------------------------------------------
// Cell canvas
// ---------------------------------------------------------------------------

struct Canvas {
    cols: usize,
    rows: usize,
    cells: Vec<(char, u8)>,
}

impl Canvas {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            cols,
            rows,
            cells: vec![(' ', 0); cols * rows],
        }
    }

    fn set(&mut self, x: usize, y: usize, ch: char, tier: u8) {
        if x < self.cols && y < self.rows {
            self.cells[y * self.cols + x] = (ch, tier);
        }
    }

    fn or_braille(&mut self, x: usize, y: usize, mask: u32, tier: u8) {
        if x >= self.cols || y >= self.rows || mask == 0 {
            return;
        }
        let cell = &mut self.cells[y * self.cols + x];
        let base = if ('\u{2800}'..='\u{28ff}').contains(&cell.0) {
            cell.0 as u32 - 0x2800
        } else {
            0
        };
        cell.0 = braille(base | mask);
        if tier > cell.1 {
            cell.1 = tier;
        }
    }

    fn lines(&self, accent: Color) -> Vec<Line<'static>> {
        let colors = tier_colors(accent);
        let mut lines = Vec::with_capacity(self.rows);
        for row in 0..self.rows {
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut run = String::new();
            let mut run_tier = self.cells[row * self.cols].1;
            for col in 0..self.cols {
                let (ch, tier) = self.cells[row * self.cols + col];
                if tier != run_tier {
                    spans.push(style_run(std::mem::take(&mut run), run_tier, &colors));
                    run_tier = tier;
                }
                run.push(ch);
            }
            spans.push(style_run(run, run_tier, &colors));
            lines.push(Line::from(spans));
        }
        lines
    }
}

fn style_run(text: String, tier: u8, colors: &[Color; 3]) -> Span<'static> {
    if tier == 0 {
        Span::raw(text)
    } else {
        Span::styled(text, Style::new().fg(colors[(tier - 1) as usize]))
    }
}

/* A 4x2 dot grid where every dot carries a colour tier. The particle and
 * trace modes paint dots at different tiers inside one cell; the cell takes
 * the highest tier of its eight dots, like cliamp's brailleGrid. */
struct BrailleGrid {
    cols: usize,
    rows: usize,
    cells: Vec<u8>,
}

impl BrailleGrid {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            cols,
            rows,
            cells: vec![0; cols * rows * 8],
        }
    }

    fn dot_cols(&self) -> usize {
        self.cols * 2
    }

    fn dot_rows(&self) -> usize {
        self.rows * 4
    }

    fn set(&mut self, x: i64, y: i64, tier: u8) {
        if x < 0 || y < 0 {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        if x >= self.dot_cols() || y >= self.dot_rows() {
            return;
        }
        let width = self.cols * 2;
        let cell = &mut self.cells[y * width + x];
        *cell = (*cell).max(tier);
    }

    fn get(&self, x: i64, y: i64) -> u8 {
        if x < 0 || y < 0 {
            return 0;
        }
        let (x, y) = (x as usize, y as usize);
        if x >= self.dot_cols() || y >= self.dot_rows() {
            return 0;
        }
        self.cells[y * self.dot_cols() + x]
    }

    fn lines(&self, accent: Color) -> Vec<Line<'static>> {
        let colors = tier_colors(accent);
        let dot_cols = self.dot_cols();
        let mut lines = Vec::with_capacity(self.rows);
        for row in 0..self.rows {
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut run = String::new();
            let mut run_tier = 0u8;
            for col in 0..self.cols {
                let mut mask = 0u32;
                let mut tier = 0u8;
                for dr in 0..4 {
                    for dc in 0..2 {
                        let t = self.cells[(row * 4 + dr) * dot_cols + col * 2 + dc];
                        if t > 0 {
                            mask |= BRAILLE_BITS[dr][dc];
                            tier = tier.max(t);
                        }
                    }
                }
                let ch = if mask == 0 { ' ' } else { braille(mask) };
                if tier != run_tier {
                    spans.push(style_run(std::mem::take(&mut run), run_tier, &colors));
                    run_tier = tier;
                }
                run.push(ch);
            }
            spans.push(style_run(run, run_tier, &colors));
            lines.push(Line::from(spans));
        }
        lines
    }
}

// ---------------------------------------------------------------------------
// Visualizer state
// ---------------------------------------------------------------------------

struct Classic {
    bar: Vec<f64>,
    peak: Vec<f64>,
    vel: Vec<f64>,
    hold: Vec<f64>,
    last: Instant,
}

impl Default for Classic {
    fn default() -> Self {
        Self {
            bar: Vec::new(),
            peak: Vec::new(),
            vel: Vec::new(),
            hold: Vec::new(),
            last: Instant::now(),
        }
    }
}

/* One LED bar every three cells: two lit cells plus a gap, exactly like
 * cliamp's classicLEDBarCount. */
fn led_bar_count(cols: usize) -> usize {
    ((cols + 1) / 3).max(1)
}

/* Pulse's dot geometry depends only on the panel size, so the per-dot
 * distance and angle are computed once and reused; only the band rotation
 * changes from frame to frame. */
struct PulseGeom {
    cols: usize,
    rows: usize,
    dist: Vec<f64>,
    angle: Vec<f64>,
}

/* ClassicLED, the Winamp-style bar display: a fast attack and a slower decay
 * on the bar body, and a peak cap that holds at the apex before falling at a
 * constant rate. */
struct Led {
    bars: usize,
    body: Vec<f64>,
    peak: Vec<f64>,
    hold: Vec<f64>,
}

impl Default for Led {
    fn default() -> Self {
        Self {
            bars: 0,
            body: Vec::new(),
            peak: Vec::new(),
            hold: Vec::new(),
        }
    }
}

impl Led {
    fn advance(&mut self, levels: &[f64], dt: f64) {
        if levels.is_empty() {
            return;
        }
        if self.body.len() != levels.len() {
            self.body = levels.to_vec();
            self.peak = levels.to_vec();
            self.hold = vec![0.0; levels.len()];
            return;
        }
        for (i, &target) in levels.iter().enumerate() {
            self.body[i] = ease_toward(self.body[i], target, 60.0, 16.0, dt);
            if self.body[i] >= self.peak[i] {
                self.peak[i] = self.body[i];
                self.hold[i] = 0.45;
            } else if self.hold[i] > 0.0 {
                self.hold[i] = (self.hold[i] - dt).max(0.0);
            } else {
                self.peak[i] = self.body[i].max(self.peak[i] - 0.55 * dt);
            }
        }
    }
}

pub struct Visualizer {
    pub enabled: bool,
    pub mode: usize,
    tap: Option<AudioTap>,
    pub tap_device: String,
    bands: Vec<f64>,
    bands64: Vec<f64>,
    smoothed: Vec<f64>,
    wave: Vec<f64>,
    stereo: Vec<[f64; 2]>,
    small: Spectrum,
    large: Spectrum,
    pub frame: u64,
    last_analyze: Instant,
    last_physics: Instant,
    phase: f64,
    seed: u64,
    classic: Classic,
    pulse_geom: Option<PulseGeom>,
    led: Led,
    led_spectrum: Spectrum,
    led_bands: Vec<f64>,
    last_cols: usize,
    last_rows: usize,
    last_sim_frame: u64,
    terrain: Terrain,
    flame: Flame,
    mosaic: Mosaic,
    sand: Sand,
    geyser: Geyser,
    red_sector: RedSector,
    yin_yang: YinYang,
    ethereal: Ethereal,
}

impl Default for Visualizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Visualizer {
    pub fn new() -> Self {
        Self {
            enabled: false,
            mode: 0,
            tap: None,
            tap_device: String::new(),
            bands: vec![0.0; DEFAULT_BANDS],
            bands64: vec![0.0; PEAK_BANDS],
            smoothed: vec![0.0; DEFAULT_BANDS],
            wave: Vec::new(),
            stereo: Vec::new(),
            small: Spectrum::new(FFT_SMALL, DEFAULT_BANDS),
            large: Spectrum::new(FFT_LARGE, PEAK_BANDS),
            frame: 0,
            last_analyze: Instant::now(),
            last_physics: Instant::now(),
            phase: 0.0,
            seed: 0x9E37_79B9_7F4A_7C15,
            classic: Classic::default(),
            pulse_geom: None,
            led: Led::default(),
            led_spectrum: Spectrum::new(FFT_SMALL, 1),
            led_bands: vec![0.0; 1],
            last_cols: 0,
            last_rows: 0,
            last_sim_frame: 0,
            terrain: Terrain::default(),
            flame: Flame::default(),
            mosaic: Mosaic::default(),
            sand: Sand::default(),
            geyser: Geyser::default(),
            red_sector: RedSector::default(),
            yin_yang: YinYang::default(),
            ethereal: Ethereal::default(),
        }
    }

    pub fn mode_name(&self) -> &'static str {
        MODE_NAMES[self.mode % MODE_NAMES.len()]
    }

    pub fn next_mode(&mut self) {
        self.mode = (self.mode + 1) % MODE_NAMES.len();
        self.classic = Classic::default();
        self.led = Led::default();
        // Cliamp rebuilds the ClassicLED driver on entry, so its band history
        // starts empty instead of inheriting the previous visit.
        self.led_spectrum = Spectrum::new(FFT_SMALL, 1);
        self.led_bands = vec![0.0; 1];
        self.frame = 0;
        self.last_sim_frame = 0;
        // Each Cliamp driver is rebuilt on entry (`OnEnter`), so its
        // simulation starts from rest instead of inheriting a previous visit.
        self.terrain = Terrain::default();
        self.flame = Flame::default();
        self.mosaic = Mosaic::default();
        self.sand = Sand::default();
        self.geyser = Geyser::default();
        self.red_sector = RedSector::default();
        self.yin_yang = YinYang::default();
        self.ethereal = Ethereal::default();
    }

    pub fn toggle(&mut self) -> bool {
        self.enabled = !self.enabled;
        if self.enabled && self.tap.is_none() {
            let tap = AudioTap::start();
            self.tap_device = tap.device.clone();
            self.tap = Some(tap);
        } else if !self.enabled {
            if let Some(tap) = self.tap.as_mut() {
                tap.stop();
            }
            self.tap = None;
        }
        self.enabled
    }

    pub fn stop(&mut self) {
        if let Some(tap) = self.tap.as_mut() {
            tap.stop();
        }
        self.tap = None;
        self.enabled = false;
    }

    pub fn available(&self) -> bool {
        self.tap.as_ref().is_some_and(|t| t.available)
    }

    fn uses_raw(mode: usize) -> bool {
        matches!(mode, 4 | 5 | 9 | 18) // Wave, Scope, Stereo, Heartbeat
    }

    pub fn tick(&mut self, playing: bool) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        let dt = (now - self.last_physics).as_secs_f64().clamp(0.0, 0.1);
        self.last_physics = now;
        self.phase += dt;

        if playing {
            self.frame = self.frame.wrapping_add(1);
            let raw = Self::uses_raw(self.mode);
            let frames = if raw { 4096 } else { 2048 };
            let stereo = match self.tap.as_ref() {
                Some(tap) if tap.available => tap.samples(frames),
                _ => synthetic(frames, self.phase, &mut self.seed),
            };
            self.stereo = stereo;
            self.wave = self.stereo.iter().map(|s| (s[0] + s[1]) / 2.0).collect();
        }

        if !playing || now.duration_since(self.last_analyze) >= ANALYZE_EVERY {
            self.last_analyze = now;
            if !playing {
                self.small.decay(&mut self.bands);
                self.large.decay(&mut self.bands64);
                self.led_spectrum.decay(&mut self.led_bands);
                self.wave.clear();
                self.stereo.clear();
            } else if self.mode == 2 {
                let mono: Vec<f64> = self.wave.iter().copied().collect();
                self.large.analyze(&mono, &mut self.bands64);
            } else if self.mode == 19 {
                // ClassicLED analyses exactly one band per LED bar, like
                // cliamp's classicLEDBarCount analysis spec.
                let bars = led_bar_count(self.last_cols);
                if self.led_bands.len() != bars {
                    self.led_spectrum = Spectrum::new(FFT_SMALL, bars);
                    self.led_bands = vec![0.0; bars];
                }
                let mono: Vec<f64> = self.wave.iter().copied().collect();
                self.led_spectrum.analyze(&mono, &mut self.led_bands);
            } else {
                let mono: Vec<f64> = self.wave.iter().copied().collect();
                self.small.analyze(&mono, &mut self.bands);
            }
        }

        for (i, target) in self.bands.iter().enumerate() {
            self.smoothed[i] = ease_toward(self.smoothed[i], *target, 34.0, 10.0, dt);
        }

        if self.mode == 19 && self.led.bars > 0 {
            let levels = resample(&self.led_bands, self.led.bars);
            self.led.advance(&levels, dt);
        }

        // Stateful Cliamp drivers advance on their 20 fps logical clock so a
        // 50 fps UI does not run the simulation two and a half times too fast.
        // While paused they keep ticking so particles can settle to rest.
        if self.last_cols >= 2 && self.last_rows >= 2 {
            let sim_frame = self.frame * 2 / 5;
            if !playing || sim_frame != self.last_sim_frame {
                self.last_sim_frame = sim_frame;
                self.advance_driver(sim_frame, playing, dt);
            }
        }
    }

    fn advance_driver(&mut self, frame: u64, playing: bool, dt: f64) {
        let bands = self.smoothed.clone();
        let cols = self.last_cols;
        let rows = self.last_rows;
        match self.mode % MODE_NAMES.len() {
            21 => self.flame.step(&bands, rows * 4, cols * 2, frame),
            23 => self.terrain.step(&bands, cols * 2, frame),
            27 => self.mosaic.step(&bands, rows, cols),
            28 => self.sand.step(&bands, rows * 4, cols * 2, frame),
            29 => self.geyser.step(&bands, rows * 4, cols * 2),
            30 => self.red_sector.advance(&bands),
            31 => self.yin_yang.step(dt, &bands, playing),
            32 if playing => self.ethereal.advance(dt),
            _ => {}
        }
    }

    pub fn render(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        if cols < 2 || rows < 2 {
            return Vec::new();
        }
        self.last_cols = cols;
        self.last_rows = rows;
        match self.mode % MODE_NAMES.len() {
            0 => self.render_bars(cols, rows, accent),
            1 => self.render_bars_dot(cols, rows, accent),
            2 => self.render_classic(cols, rows, accent),
            3 => self.render_columns(cols, rows, accent),
            4 => self.render_wave(cols, rows, accent),
            5 => self.render_scope(cols, rows, accent),
            6 => self.render_retro(cols, rows, accent),
            7 => self.render_mirror(cols, rows, accent),
            8 => self.render_pulse(cols, rows, accent),
            9 => self.render_stereo(cols, rows, accent),
            10 => self.render_rain(cols, rows, accent),
            11 => self.render_bricks(cols, rows, accent),
            12 => self.render_scatter(cols, rows, accent),
            13 => self.render_matrix(cols, rows, accent),
            14 => self.render_binary(cols, rows, accent),
            15 => self.render_sakura(cols, rows, accent),
            16 => self.render_bubbles(cols, rows, accent),
            17 => self.render_firework(cols, rows, accent),
            18 => self.render_heartbeat(cols, rows, accent),
            19 => self.render_classic_led(cols, rows, accent),
            20 => self.render_bars_outline(cols, rows, accent),
            21 => self.render_flame(cols, rows, accent),
            22 => self.render_logo(cols, rows, accent),
            23 => self.render_terrain(cols, rows, accent),
            24 => self.render_butterfly(cols, rows, accent),
            25 => self.render_ascii(cols, rows, accent),
            26 => self.render_firefly(cols, rows, accent),
            27 => self.render_mosaic(cols, rows, accent),
            28 => self.render_sand(cols, rows, accent),
            29 => self.render_geyser(cols, rows, accent),
            30 => self.render_red_sector(cols, rows, accent),
            31 => self.render_yin_yang(cols, rows, accent),
            _ => self.render_ethereal(cols, rows, accent),
        }
    }

    /* Cliamp ticks its spectrum modes at 20 fps; Drift redraws at 50 fps, so
     * the frame-driven animations read a 20 fps clock instead. */
    fn anim_frame(&self) -> u64 {
        self.frame * 2 / 5
    }

    fn bands(&self) -> &[f64] {
        &self.smoothed
    }

    #[cfg(test)]
    pub fn bands_len(&self) -> usize {
        self.smoothed.len()
    }

    #[cfg(test)]
    pub fn set_band(&mut self, i: usize, value: f64) {
        if let Some(band) = self.smoothed.get_mut(i) {
            *band = value;
        }
    }

    fn render_bars(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let bottom = (rows - 1 - row) as f64 / rows as f64;
            let top = (rows - row) as f64 / rows as f64;
            let tier = spec_tag(bottom);
            let mut x = 0;
            for (b, &level) in bands.iter().enumerate() {
                let width = band_width(bands.len(), b, cols);
                let ch = frac_block(level, bottom, top);
                for _ in 0..width {
                    c.set(x, row, ch, tier);
                    x += 1;
                }
                if band_gap(bands.len(), b, cols) {
                    c.set(x, row, ' ', 0);
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_bars_dot(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let dot_rows = rows * 4;
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let tier = spec_tag((rows - 1 - row) as f64 / rows as f64);
            let mut x = 0;
            for (b, &level) in bands.iter().enumerate() {
                let width = band_width(bands.len(), b, cols);
                if width > 0 {
                    let mut mask = 0u32;
                    for dr in 0..4 {
                        let dot_y = row * 4 + dr;
                        let norm = (dot_rows - 1 - dot_y) as f64 / dot_rows as f64;
                        if norm < level {
                            mask |= BRAILLE_BITS[dr][0] | BRAILLE_BITS[dr][1];
                        }
                    }
                    for _ in 0..width {
                        c.or_braille(x, row, mask, tier);
                        x += 1;
                    }
                }
                if band_gap(bands.len(), b, cols) {
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_columns(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let widths: Vec<usize> = (0..bands.len())
            .map(|b| band_width(bands.len(), b, cols))
            .collect();
        let interp = interpolate(bands, &widths);
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let bottom = (rows - 1 - row) as f64 / rows as f64;
            let top = (rows - row) as f64 / rows as f64;
            let tier = spec_tag(bottom);
            let mut x = 0;
            let mut off = 0;
            for (b, &w) in widths.iter().enumerate() {
                for k in 0..w {
                    c.set(x, row, frac_block(interp[off + k], bottom, top), tier);
                    x += 1;
                }
                off += w;
                if band_gap(bands.len(), b, cols) {
                    c.set(x, row, ' ', 0);
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_classic(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let n = ((cols + 1) / 2).max(1);
        let levels = resample(&self.bands64, n);
        let now = Instant::now();
        let dt = (now - self.classic.last)
            .as_secs_f64()
            .clamp(0.0, 1.0 / 6.0);
        self.classic.last = now;
        if self.classic.bar.len() != n {
            self.classic.bar = levels.clone();
            self.classic.peak = levels.clone();
            self.classic.vel = vec![0.0; n];
            self.classic.hold = vec![0.0; n];
        }
        for i in 0..n {
            if self.classic.vel[i] == 0.0
                && self.classic.peak[i] <= self.classic.bar[i] + 0.01
                && levels[i] > self.classic.peak[i]
            {
                let delta = levels[i] - self.classic.peak[i];
                self.classic.peak[i] = levels[i];
                self.classic.vel[i] = (0.8 + 1.4 * delta).min(1.7);
                self.classic.hold[i] = 0.0;
            }
        }
        for i in 0..n {
            self.classic.bar[i] = ease_toward(self.classic.bar[i], levels[i], 34.0, 10.0, dt);
            if self.classic.hold[i] > 0.0 {
                self.classic.hold[i] = (self.classic.hold[i] - dt).max(0.0);
                if self.classic.hold[i] > 0.0 {
                    continue;
                }
            }
            let prev_vel = self.classic.vel[i];
            self.classic.peak[i] += self.classic.vel[i] * dt;
            self.classic.vel[i] -= 9.5 * dt;
            self.classic.peak[i] = self.classic.peak[i].min(1.0);
            if prev_vel > 0.0
                && self.classic.vel[i] <= 0.0
                && self.classic.peak[i] > self.classic.bar[i] + 0.01
            {
                self.classic.vel[i] = 0.0;
                self.classic.hold[i] = 0.08;
                continue;
            }
            if self.classic.peak[i] <= self.classic.bar[i] {
                self.classic.peak[i] = self.classic.bar[i];
                self.classic.vel[i] = 0.0;
                self.classic.hold[i] = 0.0;
            }
        }

        let mut c = Canvas::new(cols, rows);
        let dot_rows = (rows * 4).max(1);
        for row in 0..rows {
            let bottom = (rows - 1 - row) as f64 / rows as f64;
            let top = (rows - row) as f64 / rows as f64;
            let tier = spec_tag(bottom);
            for col in 0..n {
                let x = col * 2;
                let cap = if self.classic.peak[col] > self.classic.bar[col] + 0.01 {
                    let dot_y = ((1.0 - self.classic.peak[col].min(1.0)) * (dot_rows - 1) as f64)
                        .round() as usize;
                    Some((dot_y / 4, PEAK_GLYPHS[dot_y % 4]))
                } else {
                    None
                };
                let ch = match cap {
                    Some((r, glyph)) if r == row => glyph,
                    _ => frac_block(self.classic.bar[col], bottom, top),
                };
                c.set(x, row, ch, tier);
                if col + 1 < n {
                    c.set(x + 1, row, ' ', 0);
                }
            }
        }
        c.lines(accent)
    }

    fn render_wave(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let left = [
            [0x01u32, 0x03, 0x07, 0x47],
            [0x00, 0x02, 0x06, 0x46],
            [0x00, 0x00, 0x04, 0x44],
            [0x00, 0x00, 0x00, 0x40],
        ];
        let right = [
            [0x08u32, 0x18, 0x38, 0xb8],
            [0x00, 0x10, 0x30, 0xb0],
            [0x00, 0x00, 0x20, 0xa0],
            [0x00, 0x00, 0x00, 0x80],
        ];
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        let samples = &self.wave;
        let mut spans = Vec::with_capacity(dot_cols * 2);
        let mut prev = 0usize;
        for x in 0..dot_cols {
            let sample = if samples.is_empty() {
                0.0
            } else {
                samples[x * samples.len() / dot_cols]
            };
            let y = ((1.0 - sample) * (dot_rows - 1) as f64 / 2.0)
                .round()
                .clamp(0.0, (dot_rows - 1) as f64) as usize;
            if x == 0 {
                prev = y;
            }
            let pair = (y.min(prev), y.max(prev));
            // One entry per Braille dot column: left and right sub-columns.
            spans.push(pair);
            spans.push(pair);
            prev = y;
        }
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let tier = spec_tag((rows - 1 - row) as f64 / rows as f64);
            for ch in 0..cols {
                let base = ch * 4;
                let mut mask = 0u32;
                let start = row * 4;
                let end = start + 3;
                for (idx, table) in [(base, &left), (base + 2, &right)] {
                    let (lo, hi) = spans[idx];
                    if hi >= start && lo <= end {
                        mask |=
                            table[lo.saturating_sub(start).min(3)][hi.saturating_sub(start).min(3)];
                    }
                }
                c.or_braille(ch, row, mask, tier);
            }
        }
        c.lines(accent)
    }

    fn render_scope(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        let samples = &self.wave;
        let mut grid = vec![false; dot_rows * dot_cols];
        let n = samples.len();
        if n > 1 {
            let base_delay = n / 4;
            let wobble = (self.frame as f64 * 0.02).sin() * (n / 8) as f64;
            let delay = (base_delay as f64 + wobble)
                .round()
                .max(1.0)
                .min((n - 1) as f64) as usize;
            let points = (n - delay).min(512);
            let step = ((n - delay) / points.max(1)).max(1);
            let mut px = 0usize;
            let mut py = 0usize;
            let mut first = true;
            let mut i = 0;
            while i + delay < n {
                let x = samples[i];
                let y = samples[i + delay];
                let dx = ((x + 1.0) * 0.5 * (dot_cols - 1) as f64)
                    .round()
                    .clamp(0.0, (dot_cols - 1) as f64) as usize;
                let dy = ((1.0 - y) * 0.5 * (dot_rows - 1) as f64)
                    .round()
                    .clamp(0.0, (dot_rows - 1) as f64) as usize;
                grid[dy * dot_cols + dx] = true;
                if !first {
                    let steps = dx.abs_diff(px).max(dy.abs_diff(py));
                    if steps > 0 && steps < 30 {
                        for s in 1..steps {
                            let mx = px as isize
                                + (dx as isize - px as isize) * s as isize / steps as isize;
                            let my = py as isize
                                + (dy as isize - py as isize) * s as isize / steps as isize;
                            if mx >= 0
                                && mx < dot_cols as isize
                                && my >= 0
                                && my < dot_rows as isize
                            {
                                grid[my as usize * dot_cols + mx as usize] = true;
                            }
                        }
                    }
                }
                px = dx;
                py = dy;
                first = false;
                i += step;
            }
        }
        pack_braille(&grid, dot_cols, cols, rows, accent)
    }

    fn render_retro(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        let horizon = (dot_rows * 2 / 5).max(2);
        let floor_rows = dot_rows - horizon;
        let center_x = (dot_cols - 1) as f64 / 2.0;
        let mut c = Canvas::new(cols, rows);
        let sun_r = horizon as f64 * 0.85;
        for dy in 0..horizon {
            let row_dist = (horizon - dy) as f64;
            if row_dist > sun_r {
                continue;
            }
            let half_w = (sun_r * sun_r - row_dist * row_dist).sqrt();
            if row_dist < sun_r * 0.5 {
                let sw = (sun_r * 0.15) as usize;
                if (row_dist as usize / sw) % 2 == 1 {
                    continue;
                }
            }
            let left = (center_x - half_w).max(0.0) as usize;
            let right = (center_x + half_w).min((dot_cols - 1) as f64) as usize;
            for dx in left..=right {
                set_dot(&mut c, dx, dy, 2);
            }
        }
        for dx in 0..dot_cols {
            set_dot(&mut c, dx, horizon, 1);
        }
        const V_LINES: usize = 18;
        for i in 0..=V_LINES {
            let bottom_x = i as f64 * (dot_cols - 1) as f64 / V_LINES as f64;
            for dy in horizon + 1..dot_rows {
                let t = (dy - horizon) as f64 / (floor_rows - 1).max(1) as f64;
                let x = (center_x + (bottom_x - center_x) * t).round() as usize;
                set_dot(&mut c, x, dy, 1);
            }
        }
        let scroll = self.frame as f64 * 0.08 % 1.0;
        for i in 0..10 {
            let mut z = (i as f64 + scroll) / 10.0;
            if z > 1.0 {
                z -= 1.0;
            }
            let dy = horizon + 1 + (z * z * (floor_rows - 2).max(1) as f64) as usize;
            if dy > horizon && dy < dot_rows {
                for dx in 0..dot_cols {
                    set_dot(&mut c, dx, dy, 1);
                }
            }
        }
        let mut wave = Vec::with_capacity(dot_cols);
        let max_wave = horizon as f64 * 0.85;
        for dx in 0..dot_cols {
            let pos = dx as f64 / (dot_cols - 1).max(1) as f64 * (bands.len() - 1) as f64;
            let bi = pos as usize;
            let t = (1.0 - ((pos - bi as f64) * std::f64::consts::PI).cos()) / 2.0;
            let level = if bands.is_empty() {
                0.03
            } else if bi + 1 >= bands.len() {
                bands[bands.len() - 1]
            } else {
                bands[bi] * (1.0 - t) + bands[bi + 1] * t
            };
            let y = horizon as isize - (level.max(0.03) * max_wave) as isize;
            wave.push(y.clamp(0, (dot_rows - 1) as isize) as usize);
        }
        for dx in 0..dot_cols {
            set_dot(&mut c, dx, wave[dx], 3);
            if dx > 0 {
                for y in wave[dx].min(wave[dx - 1])..=wave[dx].max(wave[dx - 1]) {
                    set_dot(&mut c, dx, y, 3);
                }
            }
        }
        c.lines(accent)
    }

    fn render_mirror(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        let mut span = (dot_cols * 84 / 100).max(2);
        span = span.min(dot_cols);
        span -= span % 2;
        let bar_count = (span / 2).max(1);
        let x0 = (dot_cols - span) / 2;
        let axis = dot_rows / 2;
        let max_radius = axis.min(dot_rows - 1 - axis);
        let mut c = Canvas::new(cols, rows);
        for x in x0..x0 + span {
            set_dot(&mut c, x, axis, 1);
        }
        let env = if bands.is_empty() {
            0.0
        } else {
            bands.iter().sum::<f64>() / bands.len() as f64
        };
        let t = self.frame as f64 * 0.016;
        let half = (bar_count - 1) as f64 / 2.0;
        for i in 0..bar_count {
            let distance = if half > 0.0 {
                (i as f64 - half).abs() / half
            } else {
                0.0
            };
            let wobble = 0.4
                + 0.6
                    * ((t * 4.6 + i as f64 * 0.42).sin() * (t * 1.9 - i as f64 * 0.13).sin()).abs();
            let amp = dot_rows as f64
                * 0.80
                * (1.0 - distance * 0.55)
                * (0.3 + 0.7 * env)
                * (0.35 + 0.65 * wobble);
            let radius = amp.round().max(1.0).min(max_radius as f64) as usize;
            let x = x0 + i * 2 + 1;
            for y in axis.saturating_sub(radius)..=(axis + radius).min(dot_rows - 1) {
                let tier = if y.abs_diff(axis) as f64 / radius.max(1) as f64 >= 0.75 {
                    3
                } else {
                    2
                };
                set_dot(&mut c, x, y, tier);
            }
        }
        c.lines(accent)
    }

    fn render_pulse(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands: Vec<f64> = self.smoothed.clone();
        let frame = self.frame;
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        let center_x = dot_cols as f64 / 2.0;
        let center_y = dot_rows as f64 / 2.0;
        let x_scale = center_y / center_x;
        let max_r = center_y - 1.0;
        let (avg, min_b, max_b) = if bands.is_empty() {
            (0.0, 0.0, 0.0)
        } else {
            let min = bands.iter().copied().fold(f64::INFINITY, f64::min);
            let max = bands.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            (bands.iter().sum::<f64>() / bands.len() as f64, min, max)
        };
        let phase = frame as f64 * 0.10 % 1.0;
        let shock_r = max_r * (0.3 + 0.7 * phase);
        let shock = avg * avg * (1.0 - phase * phase);
        let shock_thick = 0.6 + shock * 1.5;
        let breath = (frame as f64 * 0.05).sin() * 0.02;
        let two_pi = 2.0 * std::f64::consts::PI;
        let mut rot = frame as f64 * (0.015 + avg * 0.04);
        rot -= (rot / two_pi).floor() * two_pi;
        let band_scale = bands.len() as f64 / two_pi;

        let stale = self
            .pulse_geom
            .as_ref()
            .is_none_or(|g| g.cols != cols || g.rows != rows);
        if stale {
            let mut dist = vec![0.0; dot_rows * dot_cols];
            let mut angle = vec![0.0; dot_rows * dot_cols];
            for dot_y in 0..dot_rows {
                let dy = dot_y as f64 - center_y;
                for dot_x in 0..dot_cols {
                    let dx = dot_x as f64 - center_x;
                    let i = dot_y * dot_cols + dot_x;
                    dist[i] = ((dx * x_scale).powi(2) + dy.powi(2)).sqrt();
                    let mut a = dy.atan2(dx * x_scale);
                    if a < 0.0 {
                        a += two_pi;
                    }
                    angle[i] = a;
                }
            }
            self.pulse_geom = Some(PulseGeom {
                cols,
                rows,
                dist,
                angle,
            });
        }
        let geom = self.pulse_geom.as_ref().expect("pulse geometry");

        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            for col in 0..cols {
                let mut mask = 0u32;
                let mut max_norm = 0.0f64;
                for dr in 0..4 {
                    for dc in 0..2 {
                        let dot_col = col * 2 + dc;
                        let geom_i = (row * 4 + dr) * dot_cols + dot_col;
                        let dist = geom.dist[geom_i];
                        let angle = geom.angle[geom_i];
                        let energy = if bands.is_empty() {
                            0.0
                        } else {
                            let mut band_pos = (angle + rot) * band_scale;
                            if band_pos >= two_pi * band_scale {
                                band_pos -= two_pi * band_scale;
                            }
                            let bi = band_pos as usize % bands.len();
                            let next = (bi + 1) % bands.len();
                            let t = (1.0 - ((band_pos.fract()) * std::f64::consts::PI).cos()) / 2.0;
                            bands[bi] * (1.0 - t) + bands[next] * t
                        };
                        let blended = energy * 0.6 + avg * 0.4;
                        let punch = blended * blended;
                        let r = max_r * (0.08 + breath + 0.92 * punch);
                        if r > 0.5 && dist <= r {
                            max_norm = max_norm.max(dist / r);
                            mask |= BRAILLE_BITS[dr][dc];
                        } else if r > 0.5 && dist < r + 1.5 {
                            let fade = 1.0 - (dist - r) / 1.5;
                            if scatter(bi_for(angle, bands.len()), row * 4 + dr, dot_col, frame)
                                < fade * 0.7
                            {
                                mask |= BRAILLE_BITS[dr][dc];
                                max_norm = max_norm.max(0.9);
                            }
                        }
                        if shock > 0.05 && (dist - shock_r).abs() < shock_thick {
                            let fade = 1.0 - (dist - shock_r).abs() / shock_thick;
                            if fade > 0.4 {
                                mask |= BRAILLE_BITS[dr][dc];
                                max_norm = max_norm.max(0.65);
                            }
                        }
                    }
                }
                c.or_braille(col, row, mask, spec_tag(max_norm));
            }
        }
        // max_blended is only used as a cheap prefilter in Cliamp; the full
        // per-dot pass above is exact, so ignore it here.
        let _ = max_b;
        let _ = min_b;
        c.lines(accent)
    }

    fn render_stereo(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let colors = tier_colors(accent);
        let mut out = Vec::with_capacity(rows);
        if rows == 1 {
            out.push(stereo_line(
                "L ",
                self.stereo_level(0),
                self.stereo_peak(0),
                cols,
                &colors,
            ));
            return out;
        }
        let thickness = rows / 2;
        for half in 0..2 {
            for i in 0..thickness {
                let label = if i == thickness / 2 {
                    if half == 0 {
                        "L "
                    } else {
                        "R "
                    }
                } else {
                    "  "
                };
                out.push(stereo_line(
                    label,
                    self.stereo_level(half),
                    self.stereo_peak(half),
                    cols,
                    &colors,
                ));
            }
            if rows % 2 != 0 && half == 0 {
                out.push(Line::from(""));
            }
        }
        out
    }

    fn render_rain(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let frame = self.anim_frame();
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let row_norm = (rows - 1 - row) as f64 / rows as f64;
            let mut x = 0;
            for (b, &level) in bands.iter().enumerate() {
                let width = band_width(bands.len(), b, cols);
                for _ in 0..width {
                    let col = x;
                    x += 1;
                    if row_norm >= level || scatter(b, 0, col, frame / 12) > level * 1.6 + 0.1 {
                        c.set(col, row, ' ', 0);
                        continue;
                    }
                    let seed = col as u64 * 7919 + 104729;
                    let speed = 1 + (seed % 3) as usize;
                    let drop_len = 2 + ((seed / 7) % 3) as usize;
                    let cycle = rows + drop_len + 3;
                    let offset = ((seed / 13) % cycle as u64) as usize;
                    let pos = (frame as usize / speed + offset) % cycle;
                    let dist = pos as i64 - row as i64;
                    let (ch, tier) = if dist == 0 {
                        ('┃', 3)
                    } else if dist == 1 {
                        ('│', 2)
                    } else if dist > 0 && (dist as usize) < drop_len {
                        (':', 1)
                    } else {
                        (' ', 0)
                    };
                    c.set(col, row, ch, tier);
                }
                if band_gap(bands.len(), b, cols) {
                    c.set(x, row, ' ', 0);
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_bricks(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let threshold = (rows - 1 - row) as f64 / rows as f64;
            let tier = spec_tag(threshold);
            let mut x = 0;
            for (b, &level) in bands.iter().enumerate() {
                let ch = if level > threshold { '▄' } else { ' ' };
                for _ in 0..band_width(bands.len(), b, cols) {
                    c.set(x, row, ch, tier);
                    x += 1;
                }
                if band_gap(bands.len(), b, cols) {
                    c.set(x, row, ' ', 0);
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_scatter(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let dot_rows = rows * 4;
        let frame = self.anim_frame();
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let tier = spec_tag((rows - 1 - row) as f64 / rows as f64);
            let mut x = 0;
            for (b, &level) in bands.iter().enumerate() {
                let width = band_width(bands.len(), b, cols);
                for ch in 0..width {
                    let mut mask = 0u32;
                    for dr in 0..4 {
                        for dc in 0..2 {
                            let dot_row = row * 4 + dr;
                            let dot_col = ch * 2 + dc;
                            let h = scatter(b, dot_row, dot_col, frame);
                            let height_factor = 0.5
                                + 0.5 * dot_row as f64 / dot_rows.saturating_sub(1).max(1) as f64;
                            if h < level * level * height_factor {
                                mask |= BRAILLE_BITS[dr][dc];
                            }
                        }
                    }
                    c.or_braille(x, row, mask, tier);
                    x += 1;
                }
                if band_gap(bands.len(), b, cols) {
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_matrix(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let frame = self.anim_frame();
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let mut x = 0;
            for (b, &energy) in bands.iter().enumerate() {
                for _ in 0..band_width(bands.len(), b, cols) {
                    let col = x;
                    x += 1;
                    if scatter(b, 0, col, frame / 20) > energy * 1.5 + 0.1 {
                        c.set(col, row, ' ', 0);
                        continue;
                    }
                    let seed = col as u64 * 7919 + 104729;
                    let speed = 2 + (seed % 3) as usize;
                    let trail_len = 3 + ((seed / 7) % 3) as usize;
                    let cycle = rows + trail_len + 4;
                    let offset = ((seed / 13) % cycle as u64) as usize;
                    let pos = (frame as usize / speed + offset) % cycle;
                    let dist = pos as i64 - row as i64;
                    if dist < 0 || dist as usize > trail_len {
                        c.set(col, row, ' ', 0);
                    } else {
                        let char_seed = seed ^ (row as u64 * 31 + (frame / 4) * 17);
                        let ch = MATRIX_CHARS[(char_seed % MATRIX_CHARS.len() as u64) as usize];
                        let tier = match dist {
                            0 => 3,
                            1..=2 => 2,
                            _ => 1,
                        };
                        c.set(col, row, ch, tier);
                    }
                }
                if band_gap(bands.len(), b, cols) {
                    c.set(x, row, ' ', 0);
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_binary(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let frame = self.anim_frame();
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let mut x = 0;
            for (b, &energy) in bands.iter().enumerate() {
                for _ in 0..band_width(bands.len(), b, cols) {
                    let col = x;
                    x += 1;
                    let speed = (4 - (energy * 3.0) as usize).max(1);
                    let scroll = frame as usize / speed;
                    let h = scatter(b, row + scroll, col, 0);
                    let one = h < energy * 0.6 + 0.15;
                    let tier = if one && energy > 0.4 {
                        3
                    } else if one || energy > 0.3 {
                        2
                    } else {
                        1
                    };
                    c.set(col, row, if one { '1' } else { '0' }, tier);
                }
                if band_gap(bands.len(), b, cols) {
                    c.set(x, row, ' ', 0);
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_sakura(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        let frame = self.anim_frame();
        let avg = if bands.is_empty() {
            0.0
        } else {
            bands.iter().sum::<f64>() / bands.len() as f64
        };
        let petals = 12 + (avg * 16.0) as usize;
        let mut grid = vec![false; dot_rows * dot_cols];
        for p in 0..petals {
            let seed = p as u64 * 104729 + 7919;
            let shape_idx = (seed.wrapping_mul(4391) % SAKURA_SHAPES.len() as u64) as usize;
            let shape = SAKURA_SHAPES[shape_idx];
            let fall_speed = if shape_idx >= 6 { 2 } else { 1 };
            let base_x = (seed % dot_cols as u64) as i64;
            let wrap_h = dot_rows + 10;
            let base_y = (seed.wrapping_mul(3037) % wrap_h as u64) as i64;
            let y = (base_y + frame as i64 * fall_speed / 8) % wrap_h as i64 - 5;
            let sway_phase = (seed % 1000) as f64 / 1000.0 * std::f64::consts::TAU;
            let sway = (frame as f64 * 0.015 + sway_phase).sin() * 3.0;
            let x = base_x + sway as i64;
            for dot in shape {
                let dr = y + dot.0;
                let dc = x + dot.1;
                if dr >= 0 && dr < dot_rows as i64 && dc >= 0 && dc < dot_cols as i64 {
                    grid[dr as usize * dot_cols + dc as usize] = true;
                }
            }
        }
        pack_braille(&grid, dot_cols, cols, rows, accent)
    }

    fn render_bubbles(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        let frame = self.anim_frame();
        let avg = if bands.is_empty() {
            0.0
        } else {
            bands.iter().sum::<f64>() / bands.len() as f64
        };
        let mut grid = vec![false; dot_rows * dot_cols];
        for i in 0..18u64 {
            let seed = i * 104729 + 7919;
            let radius = 1.5 + (seed % 100) as f64 / 100.0 * 2.5;
            let speed_div = 3 + radius as usize;
            let wrap_h = dot_rows + (radius * 2.0) as usize + 8;
            let base_y = (seed.wrapping_mul(3037) % wrap_h as u64) as usize;
            let y = wrap_h as i64
                - 1
                - (((base_y + frame as usize / speed_div) % wrap_h) as i64)
                - radius as i64
                - 2;
            let base_x = (seed % dot_cols as u64) as i64;
            let sway_phase = (seed % 1000) as f64 / 1000.0 * std::f64::consts::TAU;
            let sway_amp = 1.5 + avg * 2.5;
            let sway = (frame as f64 * 0.03 + sway_phase).sin() * sway_amp;
            let x = base_x + sway as i64;

            let pop_zone = radius as i64 + 3;
            let pop_fade = if y < pop_zone {
                (y as f64 / pop_zone as f64).max(0.0)
            } else {
                1.0
            };
            let r_inner = radius - 0.9;
            let r_outer_sq = radius * radius;
            let r_inner_sq = r_inner * r_inner;
            let bbox = radius as i64 + 1;
            for dy in -bbox..=bbox {
                for dx in -bbox..=bbox {
                    let d2 = (dx * dx + dy * dy) as f64;
                    if d2 > r_outer_sq || d2 < r_inner_sq {
                        continue;
                    }
                    if pop_fade < 1.0 && scatter_i(i as usize, dy, dx, 0) > pop_fade {
                        continue;
                    }
                    let gy = y + dy;
                    let gx = x + dx;
                    if gy >= 0 && gy < dot_rows as i64 && gx >= 0 && gx < dot_cols as i64 {
                        grid[gy as usize * dot_cols + gx as usize] = true;
                    }
                }
            }
            if radius >= 2.0 && pop_fade > 0.5 {
                let hx = x - (radius * 0.45) as i64;
                let hy = y - (radius * 0.45) as i64;
                for d in [[0i64, 0i64], [0, 1], [1, 0]] {
                    let gy = hy + d[0];
                    let gx = hx + d[1];
                    if gy >= 0 && gy < dot_rows as i64 && gx >= 0 && gx < dot_cols as i64 {
                        grid[gy as usize * dot_cols + gx as usize] = true;
                    }
                }
            }
        }
        pack_braille(&grid, dot_cols, cols, rows, accent)
    }

    fn render_firework(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        let frame = self.anim_frame();
        let avg = if bands.is_empty() {
            0.0
        } else {
            bands.iter().sum::<f64>() / bands.len() as f64
        };
        let bursts = 5 + (avg * 9.0) as usize;
        let cycle_len = 48u64;
        let launch_len = 10u64;
        let mut grid = vec![false; dot_rows * dot_cols];
        for i in 0..bursts as u64 {
            let cycle = (frame + i * 7) / cycle_len;
            let seed = cycle * 104729 + i * 7919;
            let offset = i * cycle_len / bursts as u64 + (seed / 3) % 5;
            let local = (frame + offset) % cycle_len;
            let cx = (seed.wrapping_mul(6271) % dot_cols as u64) as i64;
            let cy =
                ((seed.wrapping_mul(4391) % (dot_rows / 2) as u64) + (dot_rows / 8) as u64) as i64;
            let (band_idx, energy) = if bands.is_empty() {
                (0, 0.0)
            } else {
                (
                    (seed % bands.len() as u64) as usize,
                    bands[(seed % bands.len() as u64) as usize],
                )
            };
            if local < launch_len {
                let progress = local as f64 / launch_len as f64;
                let trail_y =
                    dot_rows as i64 - 1 - ((dot_rows as i64 - 1 - cy) as f64 * progress) as i64;
                for dy in 0..4i64 {
                    let ty = trail_y + dy;
                    if ty >= 0 && ty < dot_rows as i64 && cx >= 0 && cx < dot_cols as i64 {
                        grid[ty as usize * dot_cols + cx as usize] = true;
                    }
                }
            } else {
                let burst_t = (local - launch_len) as f64 / (cycle_len - launch_len) as f64;
                let max_radius = 3.0 + energy * 8.0;
                let radius = max_radius * (burst_t * 3.0).min(1.0);
                let gravity = burst_t * burst_t * 5.0;
                let fade = (1.0 - burst_t * 1.3).max(0.0);
                let particles = 18 + (energy * 18.0) as usize;
                for p in 0..particles {
                    let angle = p as f64 / particles as f64 * std::f64::consts::TAU;
                    let p_seed = seed + p as u64 * 2909;
                    let speed = 0.6 + (p_seed % 400) as f64 / 1000.0;
                    let px = cx + (angle.cos() * radius * speed) as i64;
                    let py = cy + (angle.sin() * radius * speed + gravity) as i64;
                    if scatter(band_idx, p, (seed % 100) as usize, frame) > fade {
                        continue;
                    }
                    if px >= 0 && px < dot_cols as i64 && py >= 0 && py < dot_rows as i64 {
                        grid[py as usize * dot_cols + px as usize] = true;
                    }
                }
            }
        }
        pack_braille(&grid, dot_cols, cols, rows, accent)
    }

    fn render_heartbeat(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        let samples = &self.wave;
        let n = samples.len();
        let center = dot_rows as f64 / 2.0;
        let amplitude = dot_rows as f64 * 0.45;
        let base_y = dot_rows / 2;
        let mut ypos = vec![base_y; dot_cols];
        for (x, slot) in ypos.iter_mut().enumerate() {
            let sample = if n > 0 {
                samples[(x * n / dot_cols).min(n - 1)]
            } else {
                0.0
            };
            let shaped = sample * sample.abs();
            let y = (center - shaped * amplitude) as i64;
            *slot = y.clamp(0, dot_rows as i64 - 1) as usize;
        }
        let trace_tier = |y: usize| if y == base_y { 1 } else { 3 };
        let mut grid = BrailleGrid::new(cols, rows);
        for x in 0..dot_cols {
            let y = ypos[x];
            grid.set(x as i64, y as i64, trace_tier(y));
            if x > 0 {
                let prev = ypos[x - 1];
                for fy in y.min(prev)..=y.max(prev) {
                    grid.set(x as i64, fy as i64, trace_tier(fy));
                }
            }
        }
        for x in 0..dot_cols {
            if (x / 6) % 2 == 0 {
                grid.set(x as i64, base_y as i64, 1);
            }
        }
        grid.lines(accent)
    }

    fn render_classic_led(
        &mut self,
        cols: usize,
        rows: usize,
        accent: Color,
    ) -> Vec<Line<'static>> {
        let bars = led_bar_count(cols);
        self.led.bars = bars;
        if self.led.body.len() != bars {
            self.led.body = resample(&self.led_bands, bars);
            self.led.peak = self.led.body.clone();
            self.led.hold = vec![0.0; bars];
        }
        let height = rows as f64;
        let threshold = 0.5 / height;
        let mut lit = vec![0usize; bars];
        let mut peak_row = vec![usize::MAX; bars];
        for b in 0..bars {
            let lit_v = (self.led.body[b] * height + 1e-6).floor().max(0.0) as usize;
            let mut peak_seg = (self.led.peak[b] * height + 1e-6).floor().max(0.0) as usize;
            if peak_seg >= rows {
                peak_seg = rows - 1;
            }
            lit[b] = lit_v;
            if self.led.peak[b] > self.led.body[b] + threshold && peak_seg >= lit_v {
                peak_row[b] = peak_seg;
            }
        }
        let pad = cols.saturating_sub(bars * 3 - 1);
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let rfb = rows - 1 - row;
            let tier = spec_tag(rfb as f64 / height);
            let mut x = pad;
            for b in 0..bars {
                let (ch, t) = if rfb < lit[b] {
                    ('▄', tier)
                } else if rfb == peak_row[b] {
                    ('▀', tier)
                } else {
                    (' ', 0)
                };
                for _ in 0..2 {
                    c.set(x, row, ch, t);
                    x += 1;
                }
                if b + 1 < bars {
                    c.set(x, row, ' ', 0);
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_bars_outline(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.bands();
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let bottom = (rows - 1 - row) as f64 / rows as f64;
            let top = (rows - row) as f64 / rows as f64;
            let tier = spec_tag(bottom);
            let mut x = 0;
            for (b, &level) in bands.iter().enumerate() {
                let lit = level < top && level > bottom;
                for _ in 0..band_width(bands.len(), b, cols) {
                    c.set(
                        x,
                        row,
                        if lit { '─' } else { ' ' },
                        if lit { tier } else { 0 },
                    );
                    x += 1;
                }
                if band_gap(bands.len(), b, cols) {
                    c.set(x, row, ' ', 0);
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_flame(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        if dot_rows < 4 || dot_cols < 4 {
            return empty_lines(rows);
        }
        self.flame.ensure(dot_rows, dot_cols);
        let frame = self.flame.frame;
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            for col in 0..cols {
                let mut mask = 0u32;
                let mut cell_tier = 0u8;
                for dr in 0..4 {
                    for dc in 0..2 {
                        let y = row * 4 + dr;
                        let x = col * 2 + dc;
                        let heat_y = dot_rows - 1 - y;
                        let h = self.flame.heat[heat_y * dot_cols + x];
                        if h < 0.10 {
                            continue;
                        }
                        if h < 0.25 && scatter(0, y, x, frame) > h * 4.0 {
                            continue;
                        }
                        let tier = if h >= 0.55 { 2 } else { 3 };
                        mask |= BRAILLE_BITS[dr][dc];
                        cell_tier = cell_tier.max(tier);
                    }
                }
                c.or_braille(col, row, mask, cell_tier);
            }
        }
        c.lines(accent)
    }

    fn render_logo(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        let mut grid = vec![false; dot_rows * dot_cols];
        let scale_x = (dot_cols / LOGO_TOTAL_W).max(1);
        let scale_y = ((dot_rows * 3 / 4) / LOGO_LETTER_H).max(1);
        let rendered_w = LOGO_TOTAL_W * scale_x;
        let rendered_h = LOGO_LETTER_H * scale_y;
        let offset_x = (dot_cols as isize - rendered_w as isize) / 2;
        let base_offset_y = (dot_rows as isize - rendered_h as isize) / 2;
        let frame = self.anim_frame();
        let bands = self.bands();
        let letter_band = [0usize, 2, 4, 5, 7, 9];

        for li in 0..LOGO_LETTERS {
            let mut energy = 0.0;
            if !bands.is_empty() {
                let mut idx = letter_band[li];
                if idx >= bands.len() {
                    idx = idx * (bands.len() - 1) / (DEFAULT_BANDS - 1);
                }
                energy = bands[idx];
            }
            let wave = (frame as f64 * 0.06 + li as f64 * 0.9).sin() * 1.5;
            let bounce = (energy * base_offset_y as f64 * 0.3 + wave) as isize;
            let letter_x = offset_x + (li * (LOGO_LETTER_W + LOGO_GAP) * scale_x) as isize;
            let letter_y = base_offset_y - bounce;
            let fill = energy * energy * 0.75 + 0.15;
            for py in 0..LOGO_LETTER_H {
                let bits = LOGO_GLYPHS[li][py];
                for px in 0..LOGO_LETTER_W {
                    if bits & (1 << (LOGO_LETTER_W - 1 - px)) == 0 {
                        continue;
                    }
                    for sy in 0..scale_y {
                        for sx in 0..scale_x {
                            let dx = letter_x + (px * scale_x + sx) as isize;
                            let dy = letter_y + (py * scale_y + sy) as isize;
                            if dx < 0
                                || dy < 0
                                || dx >= dot_cols as isize
                                || dy >= dot_rows as isize
                            {
                                continue;
                            }
                            if scatter(li, py * scale_y + sy, px * scale_x + sx, frame) > fill {
                                continue;
                            }
                            grid[dy as usize * dot_cols + dx as usize] = true;
                        }
                    }
                }
            }
        }
        pack_braille(&grid, dot_cols, cols, rows, accent)
    }

    fn render_terrain(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        self.terrain.resize(dot_cols);
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let tier = spec_tag((rows - 1 - row) as f64 / rows as f64);
            for ch in 0..cols {
                let mut mask = 0u32;
                for dc in 0..2 {
                    let x = ch * 2 + dc;
                    let terrain_h = self.terrain.buf.get(x).copied().unwrap_or(0.0);
                    let top_dot =
                        dot_rows as i64 - 1 - (terrain_h * (dot_rows as f64 - 1.0)) as i64;
                    for dr in 0..4 {
                        if (row * 4 + dr) as i64 >= top_dot {
                            mask |= BRAILLE_BITS[dr][dc];
                        }
                    }
                }
                c.or_braille(ch, row, mask, tier);
            }
        }
        c.lines(accent)
    }

    fn render_butterfly(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        let center_x = dot_cols / 2;
        let bands = self.bands();
        let band_count = bands.len();
        let frame = self.anim_frame();
        let mut grid = vec![false; dot_rows * dot_cols];
        for dy in 0..dot_rows {
            let mut energy = 0.0;
            let mut bi = 0usize;
            if band_count > 0 {
                let band_f =
                    dy as f64 / dot_rows.saturating_sub(1).max(1) as f64 * (band_count - 1) as f64;
                bi = band_f as usize;
                let frac = band_f - bi as f64;
                if bi >= band_count - 1 {
                    bi = band_count - 1;
                    energy = bands[bi];
                } else {
                    energy = bands[bi] * (1.0 - frac) + bands[bi + 1] * frac;
                }
            }
            let t = frame as f64 * 0.08 + dy as f64 * 0.3;
            let wobble = t.sin() * 0.15;
            let wing_width = (center_x as f64 * (energy + wobble) * 0.9) as i64;
            for dx in 0..wing_width.max(0) {
                let norm = dx as f64 / wing_width.max(1) as f64;
                let mut threshold = (1.0 - norm * norm) * energy;
                if norm > 0.6 {
                    threshold *=
                        0.5 + 0.5 * (frame as f64 * 0.1 + dy as f64 * 0.5 + dx as f64 * 0.3).sin();
                }
                if scatter(bi, dy, dx as usize, frame / 3) < threshold {
                    let rx = center_x as i64 + dx;
                    if rx < dot_cols as i64 {
                        grid[dy * dot_cols + rx as usize] = true;
                    }
                    let lx = center_x as i64 - 1 - dx;
                    if lx >= 0 {
                        grid[dy * dot_cols + lx as usize] = true;
                    }
                }
            }
            if energy > 0.05 && center_x < dot_cols {
                grid[dy * dot_cols + center_x] = true;
                if center_x > 0 {
                    grid[dy * dot_cols + center_x - 1] = true;
                }
            }
        }
        pack_braille_with_level(&grid, dot_cols, cols, rows, accent, |row, rows| {
            row as f64 / rows.saturating_sub(1).max(1) as f64
        })
    }

    fn render_ascii(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let active = ((cols + 1) / 2).max(1);
        let levels = resample(self.bands(), active);
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let bottom = (rows - 1 - row) as f64 / rows as f64;
            let top = (rows - row) as f64 / rows as f64;
            let tier = spec_tag(bottom);
            let mut x = 0;
            for (i, &level) in levels.iter().enumerate() {
                c.set(x, row, shade_block(level, bottom, top), tier);
                x += 1;
                if i + 1 < levels.len() {
                    c.set(x, row, ' ', 0);
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_firefly(&self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        if dot_rows < 4 || dot_cols < 8 {
            return empty_lines(rows);
        }
        let bands = self.bands();
        let bass = band_avg(bands, 0, bands.len() / 3);
        let high = band_avg(bands, 2 * bands.len() / 3, bands.len());
        let frame = self.anim_frame();
        let mut grid = BrailleGrid::new(cols, rows);

        for x in 0..dot_cols {
            let h = 1
                + (2.5 + 1.5 * (x as f64 * 0.41).sin() + 1.0 * (x as f64 * 0.17 + 2.3).sin())
                    as i64;
            for d in 0..h {
                grid.set(x as i64, dot_rows as i64 - 1 - d, 1);
            }
        }

        const NUM_FLIES: u64 = 26;
        let wind = bass * 1.5;
        for i in 0..NUM_FLIES {
            let seed = i * 2_246_822_519 + 11;
            let fx = 0.012 + (seed % 17) as f64 / 3500.0;
            let fy = 0.018 + ((seed >> 4) % 19) as f64 / 2900.0;
            let phx = (seed % 1000) as f64 / 1000.0 * std::f64::consts::TAU;
            let phy = ((seed >> 8) % 1000) as f64 / 1000.0 * std::f64::consts::TAU;
            let t = frame as f64;
            let base_x =
                dot_cols as f64 / 2.0 + (t * fx + phx).cos() * (dot_cols as f64 - 6.0) * 0.45;
            let base_y = (dot_rows as f64 - 4.0) * 0.5
                + (t * fy + phy).sin() * (dot_rows as f64 - 6.0) * 0.4;
            let x = base_x + wind * (t * 0.02 + phx).sin();
            let y = base_y;
            if x < 0.0 || x >= dot_cols as f64 || y < 0.0 || y >= dot_rows as f64 - 1.0 {
                continue;
            }
            let xi = x as i64;
            let yi = y as i64;
            if grid.get(xi, yi) == 1 {
                continue;
            }
            let blink_phase = (t * 0.18 + i as f64 * 1.31).sin() * 0.5;
            if blink_phase + 0.5 + high * 0.4 <= 0.55 {
                grid.set(xi, yi, 2);
                continue;
            }
            grid.set(xi, yi, 3);
            for (dy, dx) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)] {
                let gx = xi + dx;
                let gy = yi + dy;
                if gx >= 0
                    && gx < dot_cols as i64
                    && gy >= 0
                    && gy < dot_rows as i64
                    && grid.get(gx, gy) != 1
                {
                    grid.set(gx, gy, 2);
                }
            }
        }
        grid.lines(accent)
    }

    fn render_mosaic(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let tiles = mosaic_tile_count(cols);
        if rows == 0 || tiles == 0 {
            return empty_lines(rows);
        }
        self.mosaic.ensure(rows, tiles, self.smoothed.len());
        let mut c = Canvas::new(cols, rows);
        for row in 0..rows {
            let mut x = 0;
            for t in 0..tiles {
                let cell = self.mosaic.cells[row * tiles + t];
                let (glyph, tier) = mosaic_level_for(cell.value);
                let tier = if tier >= 0 { (tier + 1) as u8 } else { 0 };
                for _ in 0..2 {
                    c.set(x, row, glyph, tier);
                    x += 1;
                }
                if t + 1 < tiles {
                    c.set(x, row, ' ', 0);
                    x += 1;
                }
            }
        }
        c.lines(accent)
    }

    fn render_sand(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        if dot_rows < 4 || dot_cols < 4 {
            return empty_lines(rows);
        }
        self.sand.grid.resize(dot_cols, dot_rows);
        let colors = tier_colors(accent);
        self.sand.grid.lines(rows, cols, &colors)
    }

    fn render_geyser(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        if dot_rows < 4 || dot_cols < 4 {
            return empty_lines(rows);
        }
        self.geyser.grid.resize(dot_cols, dot_rows);
        let colors = tier_colors(accent);
        self.geyser.grid.lines(rows, cols, &colors)
    }

    fn render_red_sector(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        if dot_rows < 4 || dot_cols < 16 {
            return empty_lines(rows);
        }
        let frame = self.anim_frame() as f64;
        self.red_sector
            .render(rows, cols, dot_rows, dot_cols, frame, accent)
    }

    fn render_yin_yang(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        self.yin_yang.render(cols, rows, accent)
    }

    fn render_ethereal(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        let bands = self.smoothed.clone();
        self.ethereal.render(cols, rows, &bands, accent)
    }

    fn stereo_level(&self, ch: usize) -> f64 {
        let mut sum = 0.0;
        for s in &self.stereo {
            sum += s[ch] * s[ch];
        }
        db_level((sum / self.stereo.len().max(1) as f64).sqrt())
    }

    fn stereo_peak(&self, ch: usize) -> f64 {
        let peak = self.stereo.iter().map(|s| s[ch].abs()).fold(0.0, f64::max);
        db_level(peak)
    }
}

fn bi_for(angle: f64, bands: usize) -> usize {
    if bands == 0 {
        0
    } else {
        (angle / (2.0 * std::f64::consts::PI) * bands as f64) as usize % bands
    }
}

fn scatter(band: usize, row: usize, col: usize, frame: u64) -> f64 {
    scatter_i(band, row as i64, col as i64, frame)
}

/* Same hash as cliamp's scatterHash, but with signed coordinates so the
 * bubble pop pattern can hash negative offsets the way Go's uint64 casts do. */
fn scatter_i(band: usize, row: i64, col: i64, frame: u64) -> f64 {
    let f = frame.wrapping_add((row * 3 + col) as u64) / 3;
    let mut h = (band as u64)
        .wrapping_mul(7919)
        .wrapping_add((row as u64).wrapping_mul(6271))
        .wrapping_add((col as u64).wrapping_mul(3037))
        .wrapping_add(f.wrapping_mul(104729));
    h ^= h >> 16;
    h = h.wrapping_mul(0x45d9f3b37197344b);
    h ^= h >> 16;
    (h % 10000) as f64 / 10000.0
}

fn set_dot(c: &mut Canvas, x: usize, y: usize, tier: u8) {
    let cell_x = x / 2;
    let dc = x % 2;
    let cell_y = y / 4;
    let dr = y % 4;
    c.or_braille(cell_x, cell_y, BRAILLE_BITS[dr][dc], tier);
}

fn pack_braille(
    grid: &[bool],
    dot_cols: usize,
    cols: usize,
    rows: usize,
    accent: Color,
) -> Vec<Line<'static>> {
    pack_braille_with_level(grid, dot_cols, cols, rows, accent, |row, rows| {
        (rows - 1 - row) as f64 / rows as f64
    })
}

fn pack_braille_with_level(
    grid: &[bool],
    dot_cols: usize,
    cols: usize,
    rows: usize,
    accent: Color,
    level: impl Fn(usize, usize) -> f64,
) -> Vec<Line<'static>> {
    let dot_rows = rows * 4;
    let mut c = Canvas::new(cols, rows);
    for row in 0..rows {
        for col in 0..cols {
            let mut mask = 0u32;
            for dr in 0..4 {
                for dc in 0..2 {
                    let x = col * 2 + dc;
                    let y = row * 4 + dr;
                    if x < dot_cols && y < dot_rows && grid[y * dot_cols + x] {
                        mask |= BRAILLE_BITS[dr][dc];
                    }
                }
            }
            let tier = spec_tag(level(row, rows));
            c.or_braille(col, row, mask, tier);
        }
    }
    c.lines(accent)
}

fn empty_lines(rows: usize) -> Vec<Line<'static>> {
    (0..rows).map(|_| Line::from("")).collect()
}

fn lcg_next(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state >> 33
}

fn rng64(state: &mut u64) -> f64 {
    (lcg_next(state) % 1000) as f64 / 1000.0
}

fn band_avg(values: &[f64], lo: usize, hi: usize) -> f64 {
    let hi = hi.min(values.len());
    let lo = lo.min(hi);
    if hi <= lo {
        return 0.0;
    }
    values[lo..hi].iter().sum::<f64>() / (hi - lo) as f64
}

/* Cliamp's shadeBlock: a fractional fill inside a row chooses between the
 * full block and the three shade characters. */
fn shade_block(level: f64, bottom: f64, top: f64) -> char {
    if level >= top {
        return '█';
    }
    if level > bottom {
        let frac = (level - bottom) / (top - bottom);
        if frac >= 0.75 {
            return '▓';
        }
        if frac >= 0.50 {
            return '▒';
        }
        if frac >= 0.25 {
            return '░';
        }
    }
    ' '
}

/* A braille dot grid whose dots carry arbitrary tags, used by the modes that
 * need more than the three spectrum tiers (RedSector, Ethereal) and by the
 * particle modes that store tiers per dot. A cell takes the highest tag of
 * its eight dots, exactly like cliamp's brailleGrid. */
struct TagGrid {
    dot_cols: usize,
    dot_rows: usize,
    cells: Vec<u8>,
}

impl Default for TagGrid {
    fn default() -> Self {
        Self::new()
    }
}

impl TagGrid {
    fn new() -> Self {
        Self {
            dot_cols: 0,
            dot_rows: 0,
            cells: Vec::new(),
        }
    }

    fn resize(&mut self, dot_cols: usize, dot_rows: usize) {
        let need = dot_cols * dot_rows;
        if self.dot_cols == dot_cols && self.dot_rows == dot_rows && self.cells.len() == need {
            return;
        }
        self.cells = vec![0; need];
        self.dot_cols = dot_cols;
        self.dot_rows = dot_rows;
    }

    fn ensure(&mut self, dot_cols: usize, dot_rows: usize) {
        self.resize(dot_cols, dot_rows);
        self.cells.fill(0);
    }

    fn clear(&mut self) {
        self.cells.fill(0);
    }

    fn set(&mut self, x: i64, y: i64, tag: u8) {
        if x < 0 || y < 0 {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        if x >= self.dot_cols || y >= self.dot_rows {
            return;
        }
        let cell = &mut self.cells[y * self.dot_cols + x];
        *cell = (*cell).max(tag);
    }

    fn lines(&self, rows: usize, cols: usize, colors: &[Color]) -> Vec<Line<'static>> {
        self.lines_with(rows, cols, |tag| tag_style(tag, colors))
    }

    fn lines_with(
        &self,
        rows: usize,
        cols: usize,
        style: impl Fn(u8) -> Style,
    ) -> Vec<Line<'static>> {
        let mut lines = Vec::with_capacity(rows);
        for row in 0..rows {
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut run = String::new();
            let mut run_tag = 0u8;
            for col in 0..cols {
                let mut tag = 0u8;
                if col * 2 + 1 < self.dot_cols && row * 4 + 3 < self.dot_rows {
                    let mut mask = 0u32;
                    for dr in 0..4 {
                        for dc in 0..2 {
                            let t = self.cells[(row * 4 + dr) * self.dot_cols + col * 2 + dc];
                            if t > 0 {
                                mask |= BRAILLE_BITS[dr][dc];
                                tag = tag.max(t);
                            }
                        }
                    }
                    let ch = if mask == 0 { ' ' } else { braille(mask) };
                    if tag != run_tag {
                        spans.push(tagged_run(std::mem::take(&mut run), run_tag, &style));
                        run_tag = tag;
                    }
                    run.push(ch);
                } else {
                    if run_tag != 0 {
                        spans.push(tagged_run(std::mem::take(&mut run), run_tag, &style));
                        run_tag = 0;
                    }
                    run.push(' ');
                }
            }
            spans.push(tagged_run(run, run_tag, &style));
            lines.push(Line::from(spans));
        }
        lines
    }
}

fn tag_style(tag: u8, colors: &[Color]) -> Style {
    match colors.get(tag.wrapping_sub(1) as usize) {
        Some(color) if tag > 0 => Style::new().fg(*color),
        _ => Style::new(),
    }
}

fn tagged_run(text: String, tag: u8, style: &impl Fn(u8) -> Style) -> Span<'static> {
    if tag > 0 {
        Span::styled(text, style(tag))
    } else {
        Span::raw(text)
    }
}

/* Red Sector's seven tags: four dim star colours below three bar colours. A
 * plain star is the faint twin of the bar colour above it, the way cliamp
 * draws its starfield out of the spectrum colours. */
fn red_sector_style(tag: u8, accent: Color) -> Style {
    let faint = Style::new().add_modifier(ratatui::style::Modifier::DIM);
    match tag {
        0 => Style::new(),
        1 => Style::new().fg(Color::DarkGray),
        2 => faint.fg(accent),
        3 => faint.fg(Color::LightYellow),
        4 => faint.fg(Color::LightRed),
        5 => Style::new().fg(accent),
        6 => Style::new().fg(Color::LightYellow),
        _ => Style::new().fg(Color::LightRed),
    }
}

/* Ethereal's seven tags: dim, low, mid, high, text, accent, text. */
fn ethereal_colors(accent: Color) -> [Color; 7] {
    [
        Color::DarkGray,
        accent,
        Color::LightYellow,
        Color::LightRed,
        Color::White,
        accent,
        Color::White,
    ]
}

/* YinYang's tags: water, dim, pad, red, ink, gold. */
fn yin_yang_colors(accent: Color) -> [Color; 6] {
    [
        Color::Reset,
        Color::DarkGray,
        accent,
        Color::LightRed,
        Color::White,
        Color::LightYellow,
    ]
}

fn band_layout(total: usize, cols: usize) -> (usize, usize) {
    if total == 0 || cols == 0 {
        return (0, 0);
    }
    let visible = total.min(cols);
    let gaps = (visible - 1).min(cols.saturating_sub(visible));
    (visible, gaps)
}

fn band_width(total: usize, b: usize, cols: usize) -> usize {
    let (visible, gaps) = band_layout(total, cols);
    if b >= visible {
        return 0;
    }
    let band_cols = cols - gaps;
    let base = band_cols / visible;
    let extra = band_cols % visible;
    base + usize::from(b < extra)
}

fn band_gap(total: usize, b: usize, cols: usize) -> bool {
    let (visible, gaps) = band_layout(total, cols);
    let slots = visible.saturating_sub(1);
    if b >= slots || gaps == 0 {
        return false;
    }
    (b + 1) * gaps / slots > b * gaps / slots
}

fn interpolate(bands: &[f64], widths: &[usize]) -> Vec<f64> {
    let total: usize = widths.iter().sum();
    let mut out = Vec::with_capacity(total);
    for (b, &w) in widths.iter().enumerate() {
        if w == 0 {
            continue;
        }
        let next = bands.get(b + 1).copied().unwrap_or(bands[b]);
        for k in 0..w {
            let t = k as f64 / w as f64;
            out.push(bands[b] * (1.0 - t) + next * t);
        }
    }
    out
}

fn resample(bands: &[f64], cols: usize) -> Vec<f64> {
    if cols == 0 || bands.is_empty() {
        return Vec::new();
    }
    if bands.len() == cols {
        return bands.to_vec();
    }
    if cols == 1 {
        return vec![bands[bands.len() / 2]];
    }
    let last = (bands.len() - 1) as f64;
    (0..cols)
        .map(|c| sample_linear(bands, c as f64 / (cols - 1) as f64 * last))
        .collect()
}

fn db_level(amplitude: f64) -> f64 {
    if amplitude <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * amplitude.log10();
    ((db + 48.0) / 48.0).clamp(0.0, 1.0)
}

fn stereo_line(
    label: &str,
    level: f64,
    peak: f64,
    cols: usize,
    colors: &[Color; 3],
) -> Line<'static> {
    let mut spans = vec![Span::raw(label.to_string())];
    if cols <= label.len() {
        return Line::from(spans);
    }
    let cells = cols - label.len();
    let lit = (level * cells as f64).round().min(cells as f64) as usize;
    let peak_cell = if peak > 0.0 {
        Some(((peak * cells as f64).round().max(1.0) as usize - 1).min(cells - 1))
    } else {
        None
    };
    let mut run = String::new();
    let mut tier = 0u8;
    for cell in 0..cells {
        let (ch, t) = if Some(cell) == peak_cell {
            (
                '■',
                spec_tag(cell as f64 / cells.saturating_sub(1).max(1) as f64),
            )
        } else if cell < lit {
            (
                '▮',
                spec_tag(cell as f64 / cells.saturating_sub(1).max(1) as f64),
            )
        } else {
            ('·', 0)
        };
        if t != tier {
            spans.push(style_run(std::mem::take(&mut run), tier, colors));
            tier = t;
        }
        run.push(ch);
    }
    spans.push(style_run(run, tier, colors));
    Line::from(spans)
}

// ---------------------------------------------------------------------------
// Additional Cliamp drivers
// ---------------------------------------------------------------------------

/* Terrain scrolls a side-view landscape: each dot column's height is the
 * spectrum average when it entered from the right, and the ridge glides left. */
#[derive(Default)]
struct Terrain {
    buf: Vec<f64>,
}

impl Terrain {
    fn resize(&mut self, dot_cols: usize) {
        if dot_cols == 0 {
            self.buf.clear();
            return;
        }
        if self.buf.len() == dot_cols {
            return;
        }
        let mut next = vec![0.0; dot_cols];
        let copy = self.buf.len().min(dot_cols);
        if copy > 0 {
            next[dot_cols - copy..].copy_from_slice(&self.buf[self.buf.len() - copy..]);
        }
        self.buf = next;
    }

    fn step(&mut self, bands: &[f64], dot_cols: usize, frame: u64) {
        self.resize(dot_cols);
        let n = self.buf.len();
        if n < 2 {
            return;
        }
        self.buf.copy_within(2.., 0);
        let avg = if bands.is_empty() {
            0.0
        } else {
            bands.iter().sum::<f64>() / bands.len() as f64
        };
        self.buf[n - 2] = (avg + scatter(0, 0, 0, frame) * 0.12).min(1.0);
        self.buf[n - 1] = (avg + scatter(0, 0, 1, frame) * 0.12).min(1.0);
    }
}

/* Flame is the classic doom-fire propagation: the bottom row is fed from the
 * spectrum and every cell above inherits a jittered neighbour below with a
 * little heat lost, which gives the wispy, lapping silhouette. */
struct Flame {
    heat: Vec<f64>,
    dot_rows: usize,
    dot_cols: usize,
    rng: u64,
    frame: u64,
}

impl Default for Flame {
    fn default() -> Self {
        Self {
            heat: Vec::new(),
            dot_rows: 0,
            dot_cols: 0,
            rng: 0xF1A3_C0DE_0BAD_CAFE,
            frame: 0,
        }
    }
}

impl Flame {
    fn ensure(&mut self, dot_rows: usize, dot_cols: usize) {
        if self.dot_rows == dot_rows
            && self.dot_cols == dot_cols
            && self.heat.len() == dot_rows * dot_cols
        {
            return;
        }
        self.heat = vec![0.0; dot_rows * dot_cols];
        self.dot_rows = dot_rows;
        self.dot_cols = dot_cols;
    }

    fn step(&mut self, bands: &[f64], dot_rows: usize, dot_cols: usize, frame: u64) {
        if dot_rows < 4 || dot_cols < 4 {
            return;
        }
        self.ensure(dot_rows, dot_cols);
        self.frame = frame;
        if !bands.is_empty() {
            let last = (bands.len() - 1) as f64;
            for x in 0..dot_cols {
                let pos = x as f64 / dot_cols.saturating_sub(1).max(1) as f64 * last;
                let src = sample_linear(bands, pos);
                let sparkle = (lcg_next(&mut self.rng) % 100) as f64 / 100.0 * 0.18;
                self.heat[x] = (0.30 + 0.70 * src + sparkle).min(1.05);
            }
        } else {
            for x in 0..dot_cols {
                self.heat[x] = 0.30 + (lcg_next(&mut self.rng) % 100) as f64 / 100.0 * 0.20;
            }
        }
        for y in (1..dot_rows).rev() {
            let height_frac = y as f64 / dot_rows.saturating_sub(1).max(1) as f64;
            let decay_base = 0.010 + 0.028 * height_frac;
            for x in 0..dot_cols {
                let mut r = lcg_next(&mut self.rng);
                let offset = (r % 3) as isize - 1;
                r >>= 2;
                let decay_jitter = (r % 100) as f64 / 100.0 * 0.018;
                let source_x = (x as isize + offset).clamp(0, dot_cols as isize - 1) as usize;
                let next =
                    (self.heat[(y - 1) * dot_cols + source_x] - decay_base - decay_jitter).max(0.0);
                self.heat[y * dot_cols + x] = next;
            }
        }
    }
}

/* Mosaic is a fixed heatmap of small tiles, each wired at startup to one band
 * and a personal ignition threshold, so loud passages speckle it brighter. */
#[derive(Clone, Copy)]
struct MosaicCell {
    band: usize,
    threshold: f64,
    value: f64,
}

struct Mosaic {
    rows: usize,
    tiles: usize,
    cells: Vec<MosaicCell>,
    rng: u64,
}

impl Default for Mosaic {
    fn default() -> Self {
        Self {
            rows: 0,
            tiles: 0,
            cells: Vec::new(),
            rng: 0xC1AB_1A10_15D5,
        }
    }
}

impl Mosaic {
    fn ensure(&mut self, rows: usize, tiles: usize, band_count: usize) {
        if self.rows == rows && self.tiles == tiles && self.cells.len() == rows * tiles {
            return;
        }
        self.rows = rows;
        self.tiles = tiles;
        self.cells = vec![
            MosaicCell {
                band: 0,
                threshold: 0.0,
                value: 0.0,
            };
            rows * tiles
        ];
        let band_count = band_count.max(1);
        self.rng = 0xC1AB_1A10_15D5;
        for r in 0..rows {
            let base = if rows > 1 {
                (rows - 1 - r) * (band_count - 1) / (rows - 1)
            } else {
                band_count / 2
            };
            for c in 0..tiles {
                let jitter = (lcg_next(&mut self.rng) % 5) as i64 - 2;
                let band = (base as i64 + jitter).clamp(0, band_count as i64 - 1);
                let th = 0.04 + (lcg_next(&mut self.rng) % 1000) as f64 / 1000.0 * 0.74;
                self.cells[r * tiles + c] = MosaicCell {
                    band: band as usize,
                    threshold: th,
                    value: 0.0,
                };
            }
        }
    }

    fn step(&mut self, bands: &[f64], rows: usize, cols: usize) {
        let tiles = mosaic_tile_count(cols);
        if rows == 0 || tiles == 0 {
            return;
        }
        self.ensure(rows, tiles, bands.len());
        if bands.is_empty() {
            for cell in &mut self.cells {
                cell.value *= 0.88;
            }
            return;
        }
        let band_count = bands.len();
        for cell in &mut self.cells {
            let idx = cell.band.min(band_count - 1);
            let level = bands[idx];
            if level > cell.threshold {
                let ignited = level.min(1.05);
                if ignited > cell.value {
                    cell.value = ignited;
                }
            }
            cell.value *= 0.88;
            if cell.value < 0.001 {
                cell.value = 0.0;
            }
        }
    }
}

fn mosaic_tile_count(panel_width: usize) -> usize {
    if panel_width < 2 {
        0
    } else {
        (panel_width + 1) / 3
    }
}

fn mosaic_level_for(intensity: f64) -> (char, i32) {
    if intensity >= 0.85 {
        ('█', 2)
    } else if intensity >= 0.65 {
        ('█', 1)
    } else if intensity >= 0.45 {
        ('█', 0)
    } else if intensity >= 0.28 {
        ('▓', 0)
    } else if intensity >= 0.15 {
        ('▒', 0)
    } else if intensity >= 0.05 {
        ('░', 0)
    } else {
        (' ', -1)
    }
}

/* Sand runs a falling-sand automaton; bass transients shake the bed, and an
 * overfilled bed detonates into ballistic grains. */
#[derive(Clone, Copy)]
struct SandParticle {
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    tier: u8,
}

struct Sand {
    grid: TagGrid,
    rng: u64,
    prev_bass: f64,
    particles: Vec<SandParticle>,
    explosion_ttl: i32,
}

impl Default for Sand {
    fn default() -> Self {
        Self {
            grid: TagGrid::new(),
            rng: 0x5A4D_5A4D_5A4D,
            prev_bass: 0.0,
            particles: Vec::new(),
            explosion_ttl: 0,
        }
    }
}

impl Sand {
    fn step(&mut self, bands: &[f64], dot_rows: usize, dot_cols: usize, frame: u64) {
        if dot_rows < 4 || dot_cols < 4 {
            return;
        }
        self.grid.resize(dot_cols, dot_rows);
        let bass = band_avg(bands, 0, (bands.len() / 3).max(1));
        let band_count = bands.len();

        if self.explosion_ttl > 0 || !self.particles.is_empty() {
            self.tick_explosion();
            self.prev_bass = bass;
            return;
        }

        if band_count > 0 {
            for b in 0..band_count {
                let level = bands[b];
                if level < 0.10 {
                    continue;
                }
                if rng64(&mut self.rng) > level * 0.85 {
                    continue;
                }
                let centre = (b * 2 + 1) * dot_cols / (2 * band_count);
                let spread = (dot_cols / (band_count * 2)).max(1);
                let mut x = centre as i64 + (rng64(&mut self.rng) * (2 * spread) as f64) as i64
                    - spread as i64;
                if x < 0 {
                    x = 0;
                }
                if x >= dot_cols as i64 {
                    x = dot_cols as i64 - 1;
                }
                let tier = if b < band_count / 3 {
                    3
                } else if b < 2 * band_count / 3 {
                    2
                } else {
                    1
                };
                let idx = x as usize;
                if self.grid.cells[idx] == 0 {
                    self.grid.cells[idx] = tier;
                }
            }
        }

        let delta = bass - self.prev_bass;
        self.prev_bass = bass;

        if delta > 0.06 && bass > 0.15 {
            let fill = self.grid.cells.iter().filter(|g| **g != 0).count();
            if fill as f64 / self.grid.cells.len().max(1) as f64 > 0.30 {
                self.start_explosion();
                return;
            }
        }

        if delta > 0.06 && bass > 0.15 {
            let strength = (delta * 3.5 + bass * 0.8).min(1.4);
            for y in 0..dot_rows {
                let depth = y as f64 / dot_rows.saturating_sub(1).max(1) as f64;
                let lift_prob = (strength * (0.30 + 0.70 * depth)).min(0.95);
                let lift_max = 2 + (strength * 7.0 * (0.4 + 0.6 * depth)) as i64;
                let jitter_range = 1 + (strength * 5.0) as i64;
                for x in 0..dot_cols {
                    let g = self.grid.cells[y * dot_cols + x];
                    if g == 0 {
                        continue;
                    }
                    if rng64(&mut self.rng) > lift_prob {
                        continue;
                    }
                    let lift = 1 + (rng64(&mut self.rng) * lift_max as f64) as i64;
                    let jitter = (rng64(&mut self.rng) * (2 * jitter_range + 1) as f64) as i64
                        - jitter_range;
                    let ny = (y as i64 - lift).max(0);
                    let nx = (x as i64 + jitter).clamp(0, dot_cols as i64 - 1);
                    let dest = ny as usize * dot_cols + nx as usize;
                    if self.grid.cells[dest] == 0 {
                        self.grid.cells[dest] = g;
                        self.grid.cells[y * dot_cols + x] = 0;
                    }
                }
            }
        }

        if bass > 0.30 {
            let rumble = ((bass - 0.30) * 1.8).min(0.6);
            let min_y = dot_rows / 2;
            for y in min_y..dot_rows {
                let depth = (y - min_y) as f64 / dot_rows.saturating_sub(1 + min_y).max(1) as f64;
                let prob = rumble * (0.15 + 0.55 * depth);
                for x in 0..dot_cols {
                    let g = self.grid.cells[y * dot_cols + x];
                    if g == 0 {
                        continue;
                    }
                    if rng64(&mut self.rng) > prob {
                        continue;
                    }
                    let lift = 1 + (rng64(&mut self.rng) * 2.0) as i64;
                    let jitter = (rng64(&mut self.rng) * 5.0) as i64 - 2;
                    let ny = (y as i64 - lift).max(0);
                    let nx = (x as i64 + jitter).clamp(0, dot_cols as i64 - 1);
                    let dest = ny as usize * dot_cols + nx as usize;
                    if self.grid.cells[dest] == 0 {
                        self.grid.cells[dest] = g;
                        self.grid.cells[y * dot_cols + x] = 0;
                    }
                }
            }
        }

        let left_first = frame % 2 == 0;
        for y in (0..dot_rows - 1).rev() {
            for step in 0..dot_cols {
                let x = if left_first {
                    step
                } else {
                    dot_cols - 1 - step
                };
                let g = self.grid.cells[y * dot_cols + x];
                if g == 0 {
                    continue;
                }
                if self.grid.cells[(y + 1) * dot_cols + x] == 0 {
                    self.grid.cells[(y + 1) * dot_cols + x] = g;
                    self.grid.cells[y * dot_cols + x] = 0;
                    continue;
                }
                let (diag1, diag2) = if rng64(&mut self.rng) < 0.5 {
                    (1isize, -1isize)
                } else {
                    (-1, 1)
                };
                for dx in [diag1, diag2] {
                    let nx = x as isize + dx;
                    if nx < 0 || nx >= dot_cols as isize {
                        continue;
                    }
                    let dest = (y + 1) * dot_cols + nx as usize;
                    if self.grid.cells[dest] == 0 {
                        self.grid.cells[dest] = g;
                        self.grid.cells[y * dot_cols + x] = 0;
                        break;
                    }
                }
            }
        }

        let floor = (dot_rows - 1) * dot_cols;
        for x in 0..dot_cols {
            if self.grid.cells[floor + x] != 0 && rng64(&mut self.rng) < 0.04 {
                self.grid.cells[floor + x] = 0;
            }
        }
    }

    fn start_explosion(&mut self) {
        let dot_rows = self.grid.dot_rows;
        let dot_cols = self.grid.dot_cols;
        self.particles.clear();
        for y in 0..dot_rows {
            let depth = y as f64 / dot_rows.saturating_sub(1).max(1) as f64;
            for x in 0..dot_cols {
                let g = self.grid.cells[y * dot_cols + x];
                if g == 0 {
                    continue;
                }
                self.grid.cells[y * dot_cols + x] = 0;
                let vy = -(2.0 + rng64(&mut self.rng) * 5.0 + depth * 2.0);
                let vx = (rng64(&mut self.rng) - 0.5) * 8.0;
                self.particles.push(SandParticle {
                    x: x as f64,
                    y: y as f64,
                    vx,
                    vy,
                    tier: g,
                });
            }
        }
        self.explosion_ttl = 80;
    }

    fn tick_explosion(&mut self) {
        const GRAVITY: f64 = 0.50;
        const DRAG: f64 = 0.985;
        let dot_rows = self.grid.dot_rows;
        let dot_cols = self.grid.dot_cols;
        self.grid.clear();
        let mut live = Vec::with_capacity(self.particles.len());
        for mut p in self.particles.drain(..) {
            p.vy += GRAVITY;
            p.vx *= DRAG;
            p.x += p.vx;
            p.y += p.vy;
            let ix = p.x as i64;
            let iy = p.y as i64;
            if iy < 0 || iy >= dot_rows as i64 || ix < 0 || ix >= dot_cols as i64 {
                continue;
            }
            self.grid.cells[iy as usize * dot_cols + ix as usize] = p.tier;
            live.push(p);
        }
        self.particles = live;
        if self.explosion_ttl > 0 {
            self.explosion_ttl -= 1;
        }
        if self.particles.is_empty() {
            self.explosion_ttl = 0;
        }
    }
}

/* Geyser is a bass-driven particle fountain; sustained loudness keeps a mist
 * column going and kick transients launch thick jets. */
#[derive(Clone, Copy)]
struct GeyserParticle {
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    tier: u8,
    life: i32,
}

struct Geyser {
    grid: TagGrid,
    particles: Vec<GeyserParticle>,
    rng: u64,
    prev_bass: f64,
}

impl Default for Geyser {
    fn default() -> Self {
        Self {
            grid: TagGrid::new(),
            particles: Vec::new(),
            rng: 0xFEED_5EED,
            prev_bass: 0.0,
        }
    }
}

impl Geyser {
    fn step(&mut self, bands: &[f64], dot_rows: usize, dot_cols: usize) {
        if dot_rows < 4 || dot_cols < 4 {
            return;
        }
        self.grid.ensure(dot_cols, dot_rows);
        if bands.is_empty() {
            return;
        }
        let n = bands.len();
        let bass = band_avg(bands, 0, (n / 3).max(1));
        let mid = band_avg(bands, n / 3, (2 * n / 3).max(1));
        let high = band_avg(bands, 2 * n / 3, n);
        let delta = bass - self.prev_bass;
        self.prev_bass = bass;

        let jet_x = dot_cols / 2;
        let jet_spread = (dot_cols / 16).max(2);
        let steady = bass * 0.85 + mid * 0.25 + high * 0.08;
        for _ in 0..(steady * 6.0) as i32 {
            self.spawn(
                jet_x,
                dot_rows - 1,
                jet_spread,
                1.5 + steady * 4.5,
                bass,
                mid,
            );
        }
        if delta > 0.06 && bass > 0.15 {
            let burst = 40 + (delta * 180.0) as i32;
            for _ in 0..burst {
                self.spawn(
                    jet_x,
                    dot_rows - 1,
                    jet_spread * 2,
                    4.5 + delta * 10.0 + bass * 4.0,
                    bass,
                    mid,
                );
            }
        }

        const GRAVITY: f64 = 0.30;
        const DRAG: f64 = 0.992;
        let mut live = Vec::with_capacity(self.particles.len());
        for mut p in self.particles.drain(..) {
            p.vy += GRAVITY;
            p.vx *= DRAG;
            p.x += p.vx;
            p.y += p.vy;
            p.life += 1;
            let ix = p.x as i64;
            let mut iy = p.y as i64;
            if iy >= dot_rows as i64 || ix < 0 || ix >= dot_cols as i64 || p.life > 200 {
                continue;
            }
            if iy < 0 {
                iy = 0;
            }
            let idx = iy as usize * dot_cols + ix as usize;
            self.grid.cells[idx] = self.grid.cells[idx].max(p.tier);
            live.push(p);
        }
        self.particles = live;
    }

    fn spawn(&mut self, x: usize, y: usize, spread: usize, vy: f64, bass: f64, mid: f64) {
        if self.particles.len() >= 512 {
            return;
        }
        let jx = x as i64 + (rng64(&mut self.rng) * (2 * spread + 1) as f64) as i64 - spread as i64;
        let vy_jitter = vy * (0.6 + rng64(&mut self.rng) * 0.5);
        let vx_jitter = (rng64(&mut self.rng) - 0.5) * (1.0 + vy * 0.4);
        let r = rng64(&mut self.rng);
        let tier = if r < bass {
            3
        } else if r < bass + mid {
            2
        } else {
            1
        };
        self.particles.push(GeyserParticle {
            x: jx as f64,
            y: y as f64,
            vx: vx_jitter,
            vy: -vy_jitter,
            tier,
            life: 0,
        });
    }
}

// ---------------------------------------------------------------------------
// RedSector: a tumbling wireframe equalizer over a starfield
// ---------------------------------------------------------------------------

const RS_BARS: usize = 5;
const RS_HALF_W: f64 = 0.26;
const RS_HALF_D: f64 = 0.26;
const RS_PITCH: f64 = 0.78;
const RS_GROUND: f64 = -1.05;
const RS_MIN_H: f64 = 0.40;
const RS_MAX_H: f64 = 2.30;
const RS_FOCAL: f64 = 3.2;
const RS_CAM_Z: f64 = 6.0;
const RS_ZOOM_AMP: f64 = 1.5;
const RS_MAX_STRETCH: f64 = 2.0;
const RS_COMFORT_ROWS: f64 = 40.0;
const RS_SPIN_Y: f64 = 0.105;
const RS_SPIN_X: f64 = 0.073;
const RS_ZOOM_RATE: f64 = 0.011;
const RS_RELAX: f64 = 0.001;
const RS_MIN_ENV: f64 = 0.06;
const RS_DOTS_PER_STAR: usize = 130;
const RS_MIN_STARS: usize = 6;
const RS_MAX_STARS: usize = 90;
const RS_CORNER_X: [f64; 8] = [-1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0];
const RS_CORNER_Z: [f64; 8] = [-1.0, -1.0, -1.0, -1.0, 1.0, 1.0, 1.0, 1.0];
const RS_CORNER_TOP: [bool; 8] = [false, false, true, true, false, false, true, true];
const RS_FACES: [[usize; 4]; 6] = [
    [0, 1, 2, 3],
    [5, 4, 7, 6],
    [0, 3, 7, 4],
    [1, 5, 6, 2],
    [3, 2, 6, 7],
    [0, 4, 5, 1],
];

struct RedSector {
    grid: TagGrid,
    ceiling: [f64; RS_BARS],
    floor: [f64; RS_BARS],
    heights: [f64; RS_BARS],
}

impl Default for RedSector {
    fn default() -> Self {
        Self {
            grid: TagGrid::new(),
            ceiling: [0.0; RS_BARS],
            floor: [1.0; RS_BARS],
            heights: [RS_MIN_H; RS_BARS],
        }
    }
}

impl RedSector {
    fn advance(&mut self, bands: &[f64]) {
        for i in 0..RS_BARS {
            let level = rs_band(bands, i * 2).max(rs_band(bands, i * 2 + 1));
            if level > self.ceiling[i] {
                self.ceiling[i] = level;
            } else {
                self.ceiling[i] -= RS_RELAX;
            }
            if level < self.floor[i] {
                self.floor[i] = level;
            } else {
                self.floor[i] += RS_RELAX;
            }
            if self.ceiling[i] < self.floor[i] + RS_MIN_ENV {
                self.ceiling[i] = self.floor[i] + RS_MIN_ENV;
            }
            let norm =
                ((level - self.floor[i]) / (self.ceiling[i] - self.floor[i])).clamp(0.0, 1.0);
            let target = RS_MIN_H + norm * (RS_MAX_H - RS_MIN_H);
            let rate = if target > self.heights[i] { 0.75 } else { 0.28 };
            self.heights[i] += (target - self.heights[i]) * rate;
        }
    }

    fn render(
        &mut self,
        rows: usize,
        cols: usize,
        dot_rows: usize,
        dot_cols: usize,
        frame: f64,
        accent: Color,
    ) -> Vec<Line<'static>> {
        self.grid.ensure(dot_cols, dot_rows);
        self.draw_stars(dot_rows, dot_cols, frame);
        self.draw_bars(dot_rows, dot_cols, frame);
        self.grid
            .lines_with(rows, cols, |tag| red_sector_style(tag, accent))
    }

    fn draw_stars(&mut self, dot_rows: usize, dot_cols: usize, frame: f64) {
        let count = (dot_rows * dot_cols / RS_DOTS_PER_STAR).clamp(RS_MIN_STARS, RS_MAX_STARS);
        for i in 1..=count {
            let speed = 0.10 + (i % 3) as f64 * 0.09;
            let mut x = (rs_star_hash(i, 0) * dot_cols as f64 - frame * speed) % dot_cols as f64;
            if x < 0.0 {
                x += dot_cols as f64;
            }
            let y = (rs_star_hash(i, 1) * dot_rows as f64) as i64;
            let hue = (1.0 + rs_star_hash(i, 2) * 4.0) as u8;
            self.grid.set(x as i64, y, hue.min(4));
        }
    }

    fn draw_bars(&mut self, dot_rows: usize, dot_cols: usize, frame: f64) {
        let cos_y = (frame * RS_SPIN_Y).cos();
        let sin_y = (frame * RS_SPIN_Y).sin();
        let cos_x = (frame * RS_SPIN_X).cos();
        let sin_x = (frame * RS_SPIN_X).sin();
        let cam_z = RS_CAM_Z + (frame * RS_ZOOM_RATE).sin() * RS_ZOOM_AMP;
        let (fit_x, fit_y, centre_x, centre_y) =
            rs_fit(dot_rows, dot_cols, frame, cos_x, sin_x, cos_y, sin_y, cam_z);

        let mut rx = [0.0f64; 8];
        let mut ry = [0.0f64; 8];
        let mut rz = [0.0f64; 8];
        let mut px = [0.0f64; 8];
        let mut py = [0.0f64; 8];
        for bar in 0..RS_BARS {
            let base_x = (bar as f64 - (RS_BARS - 1) as f64 / 2.0) * RS_PITCH;
            let top_y = RS_GROUND + self.heights[bar];
            let tag = rs_bar_tag(self.heights[bar]);
            for c in 0..8 {
                let y = if RS_CORNER_TOP[c] { top_y } else { RS_GROUND };
                let (x1, y1, z2, sx, sy) = rs_place(
                    base_x + RS_CORNER_X[c] * RS_HALF_W,
                    y,
                    RS_CORNER_Z[c] * RS_HALF_D,
                    cos_x,
                    sin_x,
                    cos_y,
                    sin_y,
                    cam_z,
                );
                rx[c] = x1;
                ry[c] = y1;
                rz[c] = z2;
                px[c] = centre_x + sx * fit_x;
                py[c] = centre_y - sy * fit_y;
            }
            for face in RS_FACES {
                if !rs_face_visible(
                    [rx[face[0]], ry[face[0]], rz[face[0]]],
                    [rx[face[1]], ry[face[1]], rz[face[1]]],
                    [rx[face[2]], ry[face[2]], rz[face[2]]],
                    cam_z,
                ) {
                    continue;
                }
                for e in 0..4 {
                    let from = face[e];
                    let to = face[(e + 1) % 4];
                    self.draw_line(dot_rows, dot_cols, px[from], py[from], px[to], py[to], tag);
                }
            }
        }
    }

    fn draw_line(
        &mut self,
        dot_rows: usize,
        dot_cols: usize,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        tag: u8,
    ) {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let span = dx.abs().max(dy.abs());
        if span.is_nan() || span.is_infinite() {
            return;
        }
        let steps = (span as usize + 1).min(512);
        for s in 0..=steps {
            let t = s as f64 / steps as f64;
            let x = (x0 + dx * t + 0.5).floor() as i64;
            let y = (y0 + dy * t + 0.5).floor() as i64;
            if x < 0 || x >= dot_cols as i64 || y < 0 || y >= dot_rows as i64 {
                continue;
            }
            self.grid.set(x, y, tag);
        }
    }
}

fn rs_band(bands: &[f64], i: usize) -> f64 {
    bands.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0)
}

fn rs_star_hash(i: usize, slot: usize) -> f64 {
    let mut x = (i as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add((slot as u64 + 1).wrapping_mul(0xD1B5_4A32_D192_ED03));
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    (x >> 11) as f64 / (1u64 << 53) as f64
}

fn rs_place(
    x: f64,
    y: f64,
    z: f64,
    cos_x: f64,
    sin_x: f64,
    cos_y: f64,
    sin_y: f64,
    cam_z: f64,
) -> (f64, f64, f64, f64, f64) {
    let x1 = x * cos_y + z * sin_y;
    let z1 = -x * sin_y + z * cos_y;
    let y1 = y * cos_x - z1 * sin_x;
    let z2 = y * sin_x + z1 * cos_x;
    let depth = (z2 + cam_z).max(0.35);
    let f = RS_FOCAL / depth;
    (x1, y1, z2, x1 * f, y1 * f)
}

fn rs_face_visible(p1: [f64; 3], p2: [f64; 3], p3: [f64; 3], cam_z: f64) -> bool {
    let ux = p2[0] - p1[0];
    let uy = p2[1] - p1[1];
    let uz = p2[2] - p1[2];
    let vx = p3[0] - p2[0];
    let vy = p3[1] - p2[1];
    let vz = p3[2] - p2[2];
    let nx = uy * vz - uz * vy;
    let ny = uz * vx - ux * vz;
    let nz = ux * vy - uy * vx;
    nx * p1[0] + ny * p1[1] + nz * (p1[2] + cam_z) > 0.0
}

fn rs_bar_tag(height: f64) -> u8 {
    let shown = (height - RS_MIN_H) / (RS_MAX_H - RS_MIN_H);
    if shown >= 0.6 {
        7
    } else if shown >= 0.3 {
        6
    } else {
        5
    }
}

fn rs_fit(
    dot_rows: usize,
    dot_cols: usize,
    _frame: f64,
    cos_x: f64,
    sin_x: f64,
    cos_y: f64,
    sin_y: f64,
    cam_z: f64,
) -> (f64, f64, f64, f64) {
    let hull_x = (RS_BARS - 1) as f64 / 2.0 * RS_PITCH + RS_HALF_W;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for sx in [-1.0f64, 1.0] {
        for y in [RS_GROUND, RS_GROUND + RS_MAX_H] {
            for sz in [-1.0f64, 1.0] {
                let (_, _, _, hx, hy) = rs_place(
                    sx * hull_x,
                    y,
                    sz * RS_HALF_D,
                    cos_x,
                    sin_x,
                    cos_y,
                    sin_y,
                    cam_z,
                );
                min_x = min_x.min(hx);
                max_x = max_x.max(hx);
                min_y = min_y.min(hy);
                max_y = max_y.max(hy);
            }
        }
    }
    let span_x = (max_x - min_x).max(0.001);
    let span_y = (max_y - min_y).max(0.001);
    let zoom = 0.55 + 0.30 * (0.5 + 0.5 * (_frame * RS_ZOOM_RATE).sin());
    let fit_y = (dot_rows as f64 - 1.0) / span_y * zoom;
    let stretch = (RS_COMFORT_ROWS / dot_rows as f64)
        .max(1.0)
        .min(RS_MAX_STRETCH);
    let fit_x = (fit_y * stretch).min((dot_cols as f64 - 1.0) / span_x);
    let centre_x = dot_cols as f64 / 2.0 - (min_x + max_x) / 2.0 * fit_x;
    let centre_y = dot_rows as f64 / 2.0 + (min_y + max_y) / 2.0 * fit_y;
    (fit_x, fit_y, centre_x, centre_y)
}

// ---------------------------------------------------------------------------
// Ethereal: drifting nebula clouds and warm starlight
// ---------------------------------------------------------------------------

const OMARCHY_NOISE_SIZE: usize = 64;
const OMARCHY_NOISE_LEN: usize = OMARCHY_NOISE_SIZE * OMARCHY_NOISE_SIZE;

fn omarchy_noise() -> &'static [f64; OMARCHY_NOISE_LEN] {
    static NOISE: OnceLock<[f64; OMARCHY_NOISE_LEN]> = OnceLock::new();
    NOISE.get_or_init(|| {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut out = [0.0; OMARCHY_NOISE_LEN];
        for value in out.iter_mut() {
            *value = (lcg_next(&mut state) % 100_000) as f64 / 100_000.0;
        }
        out
    })
}

#[derive(Clone, Copy, Default)]
struct NoiseX {
    i0: usize,
    i1: usize,
    s: f64,
}

#[derive(Clone, Copy, Default)]
struct NoiseY {
    r0: usize,
    r1: usize,
    s: f64,
    ns: f64,
}

fn ethereal_axis_x(coord: f64) -> NoiseX {
    const MASK: usize = OMARCHY_NOISE_SIZE - 1;
    let mut i = coord as i64;
    if i as f64 > coord {
        i -= 1;
    }
    let f = coord - i as f64;
    let i0 = (i as usize) & MASK;
    NoiseX {
        i0,
        i1: (i0 + 1) & MASK,
        s: f * f * (3.0 - 2.0 * f),
    }
}

fn ethereal_axis_y(coord: f64) -> NoiseY {
    const MASK: usize = OMARCHY_NOISE_SIZE - 1;
    let mut i = coord as i64;
    if i as f64 > coord {
        i -= 1;
    }
    let f = coord - i as f64;
    let i0 = (i as usize) & MASK;
    let s = f * f * (3.0 - 2.0 * f);
    NoiseY {
        r0: i0 * OMARCHY_NOISE_SIZE,
        r1: ((i0 + 1) & MASK) * OMARCHY_NOISE_SIZE,
        s,
        ns: 1.0 - s,
    }
}

fn ethereal_sample_noise(ax: NoiseX, ay: NoiseY) -> f64 {
    const TABLE_MASK: usize = OMARCHY_NOISE_LEN - 1;
    let table = omarchy_noise();
    let a = table[(ay.r0 | ax.i0) & TABLE_MASK];
    let b = table[(ay.r0 | ax.i1) & TABLE_MASK];
    let c = table[(ay.r1 | ax.i0) & TABLE_MASK];
    let d = table[(ay.r1 | ax.i1) & TABLE_MASK];
    (a + (b - a) * ax.s) * ay.ns + (c + (d - c) * ax.s) * ay.s
}

#[derive(Clone, Copy, Default)]
struct EtherealXCoord {
    x: f64,
    u: f64,
    u07: f64,
    u23: f64,
    u51: f64,
}

#[derive(Clone, Copy, Default)]
struct EtherealColFrame {
    u: f64,
    warp_x: NoiseX,
    n2_x: NoiseX,
    n3_x: NoiseX,
}

#[derive(Clone, Copy, Default)]
struct EtherealStar {
    x: i64,
    y: i64,
    phase: f64,
    speed: f64,
}

#[derive(Default)]
struct Ethereal {
    cols: usize,
    rows: usize,
    grid: TagGrid,
    stars: Vec<EtherealStar>,
    x_coords: Vec<EtherealXCoord>,
    centres: Vec<f64>,
    col_frames: Vec<EtherealColFrame>,
    scatter_thresholds: Vec<f64>,
    min_lights: Vec<f64>,
    elapsed: f64,
}

impl Ethereal {
    fn advance(&mut self, dt: f64) {
        let dt = if dt <= 0.0 || dt > 0.15 { 0.05 } else { dt };
        self.elapsed += dt;
    }

    fn layout(&mut self, cols: usize, rows: usize) {
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;

        self.x_coords.resize(
            dot_cols,
            EtherealXCoord {
                x: 0.0,
                u: 0.0,
                u07: 0.0,
                u23: 0.0,
                u51: 0.0,
            },
        );
        for x in 0..dot_cols {
            let xf = (x as f64 + 0.5) / dot_cols as f64;
            let u = xf * 6.8;
            self.x_coords[x] = EtherealXCoord {
                x: xf,
                u,
                u07: u * 0.7,
                u23: u * 2.3,
                u51: u * 5.1,
            };
        }
        self.centres = vec![0.0; dot_cols];
        self.col_frames = vec![EtherealColFrame::default(); dot_cols];

        let need = dot_rows * dot_cols;
        self.scatter_thresholds = vec![0.0; need];
        self.min_lights = vec![0.0; need];
        for y in 0..dot_rows {
            let row_off = y * dot_cols;
            for x in 0..dot_cols {
                let thresh = scatter(0, y, x, 0);
                self.scatter_thresholds[row_off + x] = thresh;
                self.min_lights[row_off + x] = (0.08 + thresh / 1.5 - 1e-9).max(0.10 - 1e-9);
            }
        }

        self.stars.clear();
        let mut seed = 0x4554_4845_5245_414Cu64;
        for i in 0..cols * rows {
            if rng64(&mut seed) < 0.035 {
                self.stars.push(EtherealStar {
                    x: (i % cols * 2) as i64 + (lcg_next(&mut seed) % 2) as i64,
                    y: (i / cols * 4) as i64 + (lcg_next(&mut seed) % 4) as i64,
                    phase: rng64(&mut seed) * std::f64::consts::TAU,
                    speed: 0.4 + rng64(&mut seed) * 0.7,
                });
            }
        }
    }

    fn render(
        &mut self,
        cols: usize,
        rows: usize,
        bands: &[f64],
        accent: Color,
    ) -> Vec<Line<'static>> {
        if rows == 0 || cols == 0 {
            return empty_lines(rows);
        }
        self.layout(cols, rows);
        let n = bands.len();
        let bass = band_avg(bands, 0, (n / 3).max(1)).clamp(0.0, 1.0);
        let mid = band_avg(bands, n / 3, (2 * n / 3).max(1)).clamp(0.0, 1.0);
        let high = band_avg(bands, 2 * n / 3, n).clamp(0.0, 1.0);
        let t = self.elapsed;
        let dot_rows = rows * 4;
        let dot_cols = cols * 2;
        self.grid.ensure(dot_cols, dot_rows);

        let (t09, t06, t12, t08, t07, t05, t11, t13) = (
            t * 0.09,
            t * 0.06,
            t * 0.12,
            t * 0.08,
            t * 0.07,
            t * 0.05,
            t * 0.11,
            t * 0.13,
        );

        {
            let x_coords = &self.x_coords;
            let centres = &mut self.centres;
            let col_frames = &mut self.col_frames;
            for x in 0..dot_cols {
                let xc = x_coords[x];
                centres[x] =
                    0.53 + 0.16 * (xc.x * 6.2 + t13).sin() + 0.06 * (xc.x * 13.0 - t09).sin();
                col_frames[x] = EtherealColFrame {
                    u: xc.u,
                    warp_x: ethereal_axis_x(xc.u07 + t09),
                    n2_x: ethereal_axis_x(xc.u23 + t07),
                    n3_x: ethereal_axis_x(xc.u51 - t05),
                };
            }
        }

        let cloud_span = 0.18 + 0.13 * bass;
        let inv_cloud_span = 1.0 / cloud_span;
        let rim_gain = 0.42 + 0.30 * bass + 0.30 * mid;
        let rim_cloud_coeff = 0.12236 + rim_gain;
        let intercept_rim = 0.1405 + rim_cloud_coeff;
        let slope_rim = 0.281 + rim_cloud_coeff * inv_cloud_span;
        const INTERCEPT_MAX: f64 = 0.6774;
        let slope_max = 0.61 + 0.3724 * inv_cloud_span;
        let d_cross = (intercept_rim - INTERCEPT_MAX) / (slope_rim - slope_max);

        {
            let centres = &self.centres;
            let col_frames = &self.col_frames;
            let scatter_thresholds = &self.scatter_thresholds;
            let min_lights = &self.min_lights;
            let cells = &mut self.grid.cells;
            for y in 0..dot_rows {
                let yf = y as f64 / dot_rows as f64;
                let vy = yf * 3.2;
                let warp_y = ethereal_axis_y(vy * 0.8 - t06);
                let n1_y = ethereal_axis_y(vy + t08);
                let vy2 = vy * 2.3;
                let n3_y = ethereal_axis_y(vy * 5.1 + t11);
                let row_off = y * dot_cols;
                for x in 0..dot_cols {
                    let dy = yf - centres[x];
                    let abs_dy = dy.abs();
                    if abs_dy >= 0.487 {
                        continue;
                    }
                    let cf = &col_frames[x];
                    let warp = ethereal_sample_noise(cf.warp_x, warp_y);
                    let distance = (dy + (warp - 0.5) * 0.3).abs();
                    if distance >= 0.337 {
                        continue;
                    }
                    let max_light = if distance < d_cross {
                        intercept_rim - distance * slope_rim
                    } else if distance < cloud_span {
                        INTERCEPT_MAX - distance * slope_max
                    } else {
                        0.305 - distance * 0.61
                    };
                    if max_light < min_lights[row_off + x] {
                        continue;
                    }
                    let noise = 0.60
                        * ethereal_sample_noise(ethereal_axis_x(cf.u + warp * 1.8 - t12), n1_y)
                        + 0.28 * ethereal_sample_noise(cf.n2_x, ethereal_axis_y(vy2 - warp))
                        + 0.12 * ethereal_sample_noise(cf.n3_x, n3_y);
                    let halo = 1.0 - distance * 2.0;
                    let body = ((noise - 0.30) * 1.4).max(0.0);
                    let mut light = halo * (0.06 + body * 0.25);
                    if distance < cloud_span {
                        let cloud = 1.0 - distance * inv_cloud_span;
                        if cloud > 0.0 {
                            let rim = (1.0 - (noise - 0.53).abs() * 13.0).max(0.0);
                            light += cloud * (body * 0.38 + rim * rim_gain);
                        }
                    }
                    if light < 0.10 || scatter_thresholds[row_off + x] > (light - 0.08) * 1.5 {
                        continue;
                    }
                    let tier = if light >= 0.70 {
                        5
                    } else if light >= 0.52 {
                        4
                    } else if light >= 0.35 {
                        3
                    } else if light >= 0.20 {
                        2
                    } else {
                        1
                    };
                    cells[row_off + x] = tier;
                }
            }
        }

        for star in &self.stars {
            let glow = 0.5 + 0.5 * (t * star.speed + star.phase).sin();
            if glow + high * 0.35 <= 0.36 {
                continue;
            }
            let mut tier = 2u8;
            if glow + high * 0.25 > 0.78 {
                tier = 6;
            }
            if glow + high * 0.15 > 1.02 {
                tier = 7;
                for (dx, dy) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)] {
                    self.grid.set(star.x + dx, star.y + dy, tier);
                }
            }
            self.grid.set(star.x, star.y, tier);
        }

        let colors = ethereal_colors(accent);
        self.grid.lines(rows, cols, &colors)
    }
}

// ---------------------------------------------------------------------------
// YinYang: two koi circling a lily pad
// ---------------------------------------------------------------------------

const YY_JOINTS: usize = 13;
const YY_SEG: f64 = 1.5;
const YY_FLICK_STEPS: i32 = 8;
const YY_MAX_POWER: f64 = 1.4;
const YY_SWIRL_LIFE: i32 = 12;
const YY_STANDOUT: f64 = 1.5;
const YY_REST: i32 = 20;
const YY_BASS_STEPS: usize = 40;
const YY_STEP: f64 = 0.05;
const YY_MAX_STEPS: i32 = 4;
const YY_QUIET: f64 = 0.02;
const YY_STRIP_PACE: f64 = 2.5;
const YY_ARC_STEPS: usize = 64;
const YY_GAP: f64 = 36.0;
const YY_HALF_BODY: f64 = 6.3;
const YY_NOSE: f64 = 2.6;
const YY_TAIL_FIN: f64 = 1.0;
const YY_RADII: [f64; YY_JOINTS] = [
    2.5, 2.9, 2.9, 2.7, 2.4, 2.05, 1.75, 1.45, 1.2, 1.0, 0.85, 0.7, 0.6,
];

const YY_WATER: u8 = 0;
const YY_DIM: u8 = 1;
const YY_PAD: u8 = 2;
const YY_RED: u8 = 3;
const YY_INK: u8 = 4;
const YY_GOLD: u8 = 5;
const YY_TAG_COUNT: usize = 6;

struct YyPattern {
    body: u8,
    back: [u8; YY_JOINTS],
}

const YY_PATTERNS: [YyPattern; 2] = [
    YyPattern {
        body: YY_RED,
        back: [
            0, YY_INK, YY_INK, 0, YY_INK, YY_INK, 0, 0, YY_INK, YY_INK, 0, YY_INK, 0,
        ],
    },
    YyPattern {
        body: YY_INK,
        back: [
            0, YY_RED, YY_RED, 0, 0, YY_RED, YY_RED, YY_RED, 0, 0, 0, 0, 0,
        ],
    },
];

#[derive(Clone, Copy, Default)]
struct YyPoint {
    x: f64,
    y: f64,
}

#[derive(Clone, Default)]
struct YySprite {
    px: Vec<u8>,
    w: usize,
    hx: i64,
    hy: i64,
    dx: i64,
    dy: i64,
    flicked: bool,
}

#[derive(Clone)]
struct YyKoi {
    joints: [YyPoint; YY_JOINTS],
    prev_joints: [YyPoint; YY_JOINTS],
    offset: f64,
    phase: f64,
    phase_step: f64,
    stroke: f64,
    flick: i32,
    flick_rest: i32,
    flick_power: f64,
    flick_dir: f64,
    sprite: YySprite,
}

impl YyKoi {
    fn new(offset: f64, phase: f64) -> Self {
        Self {
            joints: [YyPoint::default(); YY_JOINTS],
            prev_joints: [YyPoint::default(); YY_JOINTS],
            offset,
            phase,
            phase_step: 0.0,
            stroke: 0.6,
            flick: 0,
            flick_rest: 0,
            flick_power: 0.0,
            flick_dir: 1.0,
            sprite: YySprite::default(),
        }
    }
}

#[derive(Clone, Copy)]
struct YySwirl {
    x: f64,
    y: f64,
    angle: f64,
    spin: f64,
    life: i32,
}

#[derive(Clone, Copy)]
struct YyOnset {
    from: f64,
    to: f64,
    k: f64,
    floor: f64,
    gap: i32,
    since: i32,
    mean: f64,
    dev: f64,
}

impl YyOnset {
    fn new(from: f64, to: f64, k: f64, floor: f64, gap: i32) -> Self {
        Self {
            from,
            to,
            k,
            floor,
            gap,
            since: gap,
            mean: 0.03,
            dev: 0.02,
        }
    }

    fn step(&mut self, bands: &[f64], prev: &[f64]) -> (bool, f64) {
        let n = bands.len();
        let lo = (self.from * n as f64) as usize;
        let hi = ((self.to * n as f64) as usize)
            .min(prev.len())
            .min(bands.len());
        let mut flux = 0.0;
        for i in lo..hi {
            flux += (bands[i] - prev[i]).max(0.0);
        }
        let threshold = (self.mean + self.k * self.dev).max(self.floor);
        let hit = flux > threshold && self.since >= self.gap;
        self.mean = self.mean * 0.92 + flux * 0.08;
        self.dev = self.dev * 0.92 + (flux - self.mean).abs() * 0.08;
        if hit {
            self.since = 0;
        } else {
            self.since += 1;
        }
        (
            hit,
            if threshold > 0.0 {
                flux / threshold
            } else {
                0.0
            },
        )
    }
}

struct YinYang {
    w: usize,
    h: usize,
    strip: bool,
    cx: f64,
    cy: f64,
    radius: f64,
    size: f64,
    pad: f64,
    lap: f64,
    track_len: f64,
    waves: f64,
    wave_arc: Vec<f64>,
    angle: f64,
    loud: f64,
    mood: f64,
    bloom: f64,
    breath: f64,
    bass_levels: [f64; YY_BASS_STEPS],
    bass_next: usize,
    bass_count: usize,
    pending: f64,
    lo: Vec<f64>,
    hi: Vec<f64>,
    prev: Vec<f64>,
    kick: YyOnset,
    snare: YyOnset,
    hat: YyOnset,
    koi: [YyKoi; 2],
    swirls: Vec<YySwirl>,
    px: Vec<u8>,
    fine: Vec<u8>,
}

impl Default for YinYang {
    fn default() -> Self {
        Self {
            w: 0,
            h: 0,
            strip: false,
            cx: 0.0,
            cy: 0.0,
            radius: 0.0,
            size: 0.0,
            pad: 0.0,
            lap: 0.0,
            track_len: 0.0,
            waves: 1.0,
            wave_arc: Vec::new(),
            angle: 0.0,
            loud: 0.3,
            mood: 0.3,
            bloom: 0.4,
            breath: 0.0,
            bass_levels: [0.0; YY_BASS_STEPS],
            bass_next: 0,
            bass_count: 0,
            pending: 0.0,
            lo: Vec::new(),
            hi: Vec::new(),
            prev: Vec::new(),
            kick: YyOnset::new(0.0, 0.3, 2.0, 0.05, 6),
            snare: YyOnset::new(0.3, 0.6, 2.0, 0.04, 5),
            hat: YyOnset::new(0.6, 1.0, 1.8, 0.025, 4),
            koi: [YyKoi::new(0.0, 0.0), YyKoi::new(0.0, 0.0)],
            swirls: Vec::new(),
            px: Vec::new(),
            fine: Vec::new(),
        }
    }
}

impl YinYang {
    fn step(&mut self, dt: f64, bands: &[f64], playing: bool) {
        if self.w == 0 || self.h == 0 {
            return;
        }
        let mut steps = 1;
        if dt > 0.0 {
            self.pending += dt;
            steps = (self.pending / YY_STEP) as i32;
            self.pending -= steps as f64 * YY_STEP;
            if steps > YY_MAX_STEPS {
                steps = YY_MAX_STEPS;
                self.pending = 0.0;
            }
        }
        for _ in 0..steps.max(0) {
            self.advance(bands, playing);
        }
    }

    fn layout(&mut self, w: usize, h: usize) {
        self.w = w;
        self.h = h;
        let wd = w as f64;
        let hd = h as f64;
        self.cx = wd / 2.0;
        self.cy = hd / 2.0;
        self.strip = wd > hd * 3.0;
        if self.strip {
            self.size = (hd * 0.84 / (2.0 * YY_HALF_BODY)).min(wd / 80.0);
            self.radius = (hd * 0.3).min(self.size * 4.5);
            let hidden = YY_SEG * (YY_JOINTS - 1) as f64 + YY_NOSE + YY_TAIL_FIN;
            self.lap = (wd + hidden * self.size).round();
            self.waves = (self.lap / (55.0 * self.size)).round().max(1.0);
            self.pad = 0.0;
            let wave = self.lap / self.waves;
            self.wave_arc.clear();
            self.wave_arc.push(0.0);
            for i in 1..=YY_ARC_STEPS {
                let x0 = (i - 1) as f64 * wave / YY_ARC_STEPS as f64;
                let x1 = i as f64 * wave / YY_ARC_STEPS as f64;
                let dy = ((std::f64::consts::TAU * x1 / wave).cos()
                    - (std::f64::consts::TAU * x0 / wave).cos())
                    * self.radius;
                let prev = *self.wave_arc.last().unwrap_or(&0.0);
                self.wave_arc
                    .push(prev + ((x1 - x0).powi(2) + dy * dy).sqrt());
            }
            self.track_len = self.waves * self.wave_arc[YY_ARC_STEPS];
        } else {
            let m = wd.min(hd).min(160.0);
            self.radius = m * 0.36;
            self.lap = std::f64::consts::TAU * self.radius;
            self.track_len = self.lap;
            self.pad = m * 0.17;
            self.size = (m * 0.34 * 1.35 / 18.0)
                .min((wd / 2.0 - self.radius) / YY_HALF_BODY)
                .min((hd / 2.0 - self.radius) / YY_HALF_BODY);
        }
        self.koi[0] = YyKoi::new(0.0, 0.0);
        self.koi[1] = YyKoi::new(std::f64::consts::PI, 1.5);
        if self.strip {
            self.koi[0].offset = -self.to_angle(YY_GAP);
            self.koi[1].offset = 0.0;
        }
        for i in 0..2 {
            self.line_up(i);
            self.koi[i].prev_joints = self.koi[i].joints;
        }
        self.swirls.clear();
    }

    fn to_angle(&self, dist: f64) -> f64 {
        if self.track_len <= 0.0 {
            return 0.0;
        }
        dist * self.size * std::f64::consts::TAU / self.track_len
    }

    fn line_up(&mut self, idx: usize) {
        let mut a = self.angle + self.koi[idx].offset;
        let step = self.to_angle(YY_SEG);
        let mut joints = [YyPoint::default(); YY_JOINTS];
        for joint in joints.iter_mut() {
            *joint = self.track_point(a);
            a -= step;
        }
        self.koi[idx].joints = joints;
        self.follow(idx);
    }

    fn track_point(&self, a: f64) -> YyPoint {
        if !self.strip {
            return YyPoint {
                x: self.cx + a.cos() * self.radius,
                y: self.cy + a.sin() * self.radius,
            };
        }
        let per = self.wave_arc[YY_ARC_STEPS];
        let mut s = a / std::f64::consts::TAU * self.track_len;
        let n = (s / per).floor();
        s -= n * per;
        let mut i = self.wave_arc.partition_point(|v| *v < s);
        i = i.clamp(1, YY_ARC_STEPS);
        let t = (s - self.wave_arc[i - 1]) / (self.wave_arc[i] - self.wave_arc[i - 1]);
        let wave = self.lap / self.waves;
        let x = ((i - 1) as f64 + t) * wave / YY_ARC_STEPS as f64;
        YyPoint {
            x: n * wave + x + self.w as f64 * 0.6,
            y: self.cy + (std::f64::consts::TAU * x / wave).cos() * self.radius,
        }
    }

    fn follow(&mut self, idx: usize) {
        let seg = YY_SEG * self.size;
        for j in 1..YY_JOINTS {
            let a = self.koi[idx].joints[j - 1];
            let b = &mut self.koi[idx].joints[j];
            let dx = b.x - a.x;
            let dy = b.y - a.y;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > 0.0 {
                b.x = a.x + dx / dist * seg;
                b.y = a.y + dy / dist * seg;
            }
        }
    }

    fn advance(&mut self, bands: &[f64], playing: bool) {
        let n = bands.len();
        if self.lo.len() != n {
            self.lo = vec![1.0; n];
            self.hi = vec![0.0; n];
            self.prev.clear();
        }
        let mut energy = 0.0;
        let mut avg = 0.0;
        for (i, &b) in bands.iter().enumerate() {
            energy += b;
            self.hi[i] = b.max(self.hi[i] - 0.004);
            self.lo[i] = b.min(self.lo[i] + 0.004);
            avg += ((b - self.lo[i]) / (self.hi[i] - self.lo[i]).max(0.12)).clamp(0.0, 1.0);
        }
        if n > 0 {
            energy /= n as f64;
            avg /= n as f64;
        }
        let quiet = !playing || energy < YY_QUIET;
        if playing {
            self.loud += (avg - self.loud) * 0.05;
            self.mood += (avg - self.mood) * 0.01;
            let target = if quiet {
                0.0
            } else {
                ((self.mood - 0.1) / 0.5).clamp(0.0, 1.0)
            };
            self.bloom += (target - self.bloom) * 0.02;
        }

        if !self.prev.is_empty() {
            let drums = [
                (0usize, 0usize, self.strip),
                (1, 0, !self.strip),
                (2, 1, true),
            ];
            for (onset_idx, koi_idx, here) in drums {
                let (hit, strength) = {
                    let onset = match onset_idx {
                        0 => &mut self.kick,
                        1 => &mut self.snare,
                        _ => &mut self.hat,
                    };
                    onset.step(bands, &self.prev)
                };
                if hit
                    && here
                    && !quiet
                    && strength >= YY_STANDOUT
                    && self.koi[koi_idx].flick_rest == 0
                {
                    let power = (0.6 + 0.3 * strength).min(YY_MAX_POWER);
                    let k = &mut self.koi[koi_idx];
                    if k.flick == 0 {
                        k.flick_power = power;
                        k.flick_dir = -k.flick_dir;
                    }
                    k.flick = k.flick.max(YY_FLICK_STEPS - k.flick);
                    k.flick_rest = YY_REST;
                }
            }
        }
        self.prev.clear();
        self.prev.extend_from_slice(bands);

        self.breath *= 0.8;
        if playing && n > 0 {
            let low = (n / 5).max(1);
            let level = bands[..low].iter().sum::<f64>() / low as f64;
            self.bass_levels[self.bass_next] = level;
            self.bass_next = (self.bass_next + 1) % YY_BASS_STEPS;
            self.bass_count = (self.bass_count + 1).min(YY_BASS_STEPS);
            if !quiet && !self.strip {
                let mut lo = level;
                let mut hi = level;
                for &b in &self.bass_levels[..self.bass_count] {
                    lo = lo.min(b);
                    hi = hi.max(b);
                }
                self.breath = (level - lo) / (hi - lo).max(0.08);
            }
        }

        if playing {
            let mut pace;
            if quiet {
                pace = 0.066;
            } else if self.strip {
                pace = 0.11 + 0.22 * self.loud;
            } else {
                pace = 0.09 + 0.13 * self.mood;
            }
            if self.strip {
                let least = if quiet { 0.7 } else { 1.0 + 1.0 * self.loud };
                pace = (pace * YY_STRIP_PACE).max(least / self.size.max(1e-6));
            }
            self.angle += self.to_angle(pace);
        }

        let (mut stroke, mut beat) = (0.1, 0.09);
        if !quiet {
            stroke = 0.3 + self.mood;
            beat = 0.125 + 0.085 * self.mood;
        }
        for i in 0..2 {
            {
                let k = &mut self.koi[i];
                k.prev_joints = k.joints;
                k.phase_step = 0.0;
                k.flick_rest = (k.flick_rest - 1).max(0);
                k.stroke += (stroke - k.stroke) * 0.02;
            }
            if playing {
                let head = self.track_point(self.angle + self.koi[i].offset);
                let k = &mut self.koi[i];
                k.phase_step = beat;
                k.phase += beat;
                k.joints[0] = head;
                self.follow(i);
            }
            if self.koi[i].flick == YY_FLICK_STEPS && !self.strip {
                let tail = self.koi[i].joints[YY_JOINTS - 1];
                let root = self.koi[i].joints[YY_JOINTS - 2];
                let out = (tail.y - root.y).atan2(tail.x - root.x)
                    + self.koi[i].flick_dir * std::f64::consts::FRAC_PI_2;
                self.swirls.push(YySwirl {
                    x: tail.x + out.cos() * 1.2 * self.size,
                    y: tail.y + out.sin() * 1.2 * self.size,
                    angle: out,
                    spin: self.koi[i].flick_dir,
                    life: YY_SWIRL_LIFE,
                });
            }
            if self.koi[i].flick > 0 {
                self.koi[i].flick -= 1;
            }
        }
        self.swirls.retain_mut(|s| {
            s.life -= 1;
            s.life > 0
        });
    }

    fn render(&mut self, cols: usize, rows: usize, accent: Color) -> Vec<Line<'static>> {
        if rows == 0 || cols == 0 {
            return empty_lines(rows);
        }
        let w = cols * 2;
        let h = rows * 4;
        if w != self.w || h != self.h {
            self.layout(w, h);
        }
        let mut px = std::mem::take(&mut self.px);
        px.clear();
        px.resize(w * h, 0);
        let mut fine = std::mem::take(&mut self.fine);
        let size = self.size;
        let strip = self.strip;
        let lap = self.lap.round() as usize;
        {
            let mut pixels = YyPixels {
                px: &mut px,
                w,
                h,
                strip,
                lap,
            };
            for swarm in &self.swirls {
                yy_draw_swirl(&mut pixels, size, *swarm);
            }
            let ahead = if self.pending > 0.0 {
                (self.pending / YY_STEP).min(1.0)
            } else {
                0.0
            };
            for i in 0..2 {
                let mut k = self.koi[i].clone();
                for j in 0..YY_JOINTS {
                    k.joints[j].x += (k.joints[j].x - k.prev_joints[j].x) * ahead;
                    k.joints[j].y += (k.joints[j].y - k.prev_joints[j].y) * ahead;
                }
                k.phase += k.phase_step * ahead;
                yy_draw_koi(&mut pixels, size, &mut k, &YY_PATTERNS[i], &mut fine);
                self.koi[i].sprite = k.sprite;
            }
            if self.pad > 0.0 {
                let r = self.pad;
                let (notch_x, notch_y, notch_tan) = (0.9f64.cos(), 0.9f64.sin(), 0.28f64.tan());
                let y_min = (self.cy - r).floor().max(0.0) as usize;
                let y_max = ((self.cy + r).ceil() as usize).min(h.saturating_sub(1));
                let x_min = (self.cx - r).floor().max(0.0) as usize;
                let x_max = ((self.cx + r).ceil() as usize).min(w.saturating_sub(1));
                for y in y_min..=y_max {
                    let dy = (y as f64 + 0.5 - self.cy) / r;
                    let dy2 = dy * dy;
                    if dy2 > 1.0 {
                        continue;
                    }
                    for x in x_min..=x_max {
                        let dx = (x as f64 + 0.5 - self.cx) / r;
                        let d2 = dx * dx + dy2;
                        if d2 > 1.0 {
                            continue;
                        }
                        let ahead = dx * notch_x + dy * notch_y;
                        let aside = dx * notch_y - dy * notch_x;
                        if ahead > 0.0 && aside.abs() < notch_tan * ahead && d2 > 0.04 {
                            continue;
                        }
                        pixels.px[y * w + x] = YY_PAD;
                    }
                }
            }
            let (outer, inner) = (
                0.5 + 0.12 * self.bloom + 0.2 * self.breath,
                0.3 + 0.08 * self.bloom + 0.08 * self.breath,
            );
            yy_draw_lotus(&mut pixels, self.pad, self.cx, self.cy, outer, inner);
        }
        self.px = px;
        self.fine = fine;
        self.encode(rows, cols, accent)
    }

    fn encode(&self, rows: usize, cols: usize, accent: Color) -> Vec<Line<'static>> {
        let colors = yin_yang_colors(accent);
        let mut lines = Vec::with_capacity(rows);
        for row in 0..rows {
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut run = String::new();
            let mut style = (0u8, 0u8);
            for col in 0..cols {
                let i = row * 4 * self.w + col * 2;
                let mut sub = [0u8; 6];
                let mut empty = true;
                for sc in 0..2 {
                    let r0 = self.px[i + sc];
                    let r1 = self.px[i + self.w + sc];
                    let r2 = self.px[i + 2 * self.w + sc];
                    let r3 = self.px[i + 3 * self.w + sc];
                    sub[sc] = r0;
                    sub[2 + sc] = yy_middle(r1, r2);
                    sub[4 + sc] = r3;
                    empty = empty && (r0 | r1 | r2 | r3) == YY_WATER;
                }
                if empty {
                    if style != (0, 0) {
                        spans.push(yy_span(std::mem::take(&mut run), style, &colors));
                        style = (0, 0);
                    }
                    run.push(' ');
                    continue;
                }
                let mut count = [0usize; YY_TAG_COUNT];
                for &t in &sub {
                    count[t as usize] += 1;
                }
                let mut bg = YY_WATER;
                let mut fg: i32 = -1;
                if count[YY_WATER as usize] == 0 {
                    bg = YY_DIM;
                    for t in (YY_DIM + 1)..YY_TAG_COUNT as u8 {
                        if count[t as usize] > count[bg as usize] {
                            bg = t;
                        }
                    }
                }
                for t in YY_DIM..YY_TAG_COUNT as u8 {
                    if t != bg
                        && count[t as usize] > 0
                        && (fg < 0 || count[t as usize] > count[fg as usize])
                    {
                        fg = t as i32;
                    }
                }
                let mut next = (0u8, 0u8);
                let glyph = if fg < 0 && bg == YY_WATER {
                    ' '
                } else if fg < 0 {
                    next = (bg, 0);
                    '█'
                } else {
                    let mut p = 0u8;
                    for (idx, &t) in sub.iter().enumerate() {
                        if t != bg && t != YY_WATER {
                            p |= 1 << idx;
                        }
                    }
                    next = if bg == YY_WATER {
                        (fg as u8, 0)
                    } else {
                        (fg as u8, bg)
                    };
                    sextant_rune(p)
                };
                if next != style {
                    spans.push(yy_span(std::mem::take(&mut run), style, &colors));
                    style = next;
                }
                run.push(glyph);
            }
            spans.push(yy_span(run, style, &colors));
            lines.push(Line::from(spans));
        }
        lines
    }
}

struct YyPixels<'a> {
    px: &'a mut [u8],
    w: usize,
    h: usize,
    strip: bool,
    lap: usize,
}

impl YyPixels<'_> {
    fn set(&mut self, x: i64, y: i64, tag: u8) {
        let mut x = x;
        if self.strip && self.lap > 0 {
            let lap = self.lap as i64;
            x %= lap;
            if x < 0 {
                x += lap;
            }
        }
        if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
            return;
        }
        self.px[y as usize * self.w + x as usize] = tag;
    }

    fn plot(&mut self, x: f64, y: f64, tag: u8) {
        self.set(x.floor() as i64, y.floor() as i64, tag);
    }

    fn fill(&mut self, cx: f64, cy: f64, r: f64, tag: u8) {
        if r <= 0.0 {
            return;
        }
        let y_min = (cy - r).floor().max(0.0) as i64;
        let y_max = (cy + r).ceil().min(self.h as f64 - 1.0) as i64;
        let x_min = (cx - r).floor().max(0.0) as i64;
        let x_max = (cx + r).ceil().min(self.w as f64 - 1.0) as i64;
        for y in y_min..=y_max {
            let dy = (y as f64 + 0.5 - cy) / r;
            let dy2 = dy * dy;
            if dy2 > 1.0 {
                continue;
            }
            for x in x_min..=x_max {
                let dx = (x as f64 + 0.5 - cx) / r;
                if dx * dx + dy2 <= 1.0 {
                    self.set(x, y, tag);
                }
            }
        }
    }
}

fn yy_tail_bend(k: &YyKoi) -> f64 {
    let wave = (std::f64::consts::PI * k.flick as f64 / YY_FLICK_STEPS as f64).sin();
    0.6 * wave * wave * k.flick_power
}

fn yy_middle(a: u8, b: u8) -> u8 {
    if a == b {
        a
    } else if a == YY_WATER || b == YY_WATER {
        YY_WATER
    } else {
        a.min(b)
    }
}

fn yy_petal() -> &'static [f64; 65] {
    static PETAL: OnceLock<[f64; 65]> = OnceLock::new();
    PETAL.get_or_init(|| {
        let mut w = [0.0; 65];
        for (i, value) in w.iter_mut().enumerate() {
            *value = 0.36
                * (std::f64::consts::PI * (i as f64 / 64.0).powf(0.8))
                    .sin()
                    .powf(0.6);
        }
        w
    })
}

fn yy_petal_width(along: f64) -> f64 {
    let f = along * 64.0;
    let i = (f as usize).min(63);
    let table = yy_petal();
    table[i] + (table[i + 1] - table[i]) * (f - i as f64)
}

fn yy_draw_swirl(pix: &mut YyPixels, size: f64, s: YySwirl) {
    let open = (YY_SWIRL_LIFE - s.life) as f64 / YY_SWIRL_LIFE as f64;
    let r = (1.0 + 2.5 * open) * size;
    const POINTS: usize = 14;
    for i in 0..=POINTS {
        let t = i as f64 / POINTS as f64;
        if t >= 1.0 - open * 0.6 {
            break;
        }
        let a = s.angle + t * 4.5 * s.spin;
        let rr = r * (0.4 + 0.6 * t);
        pix.plot(s.x + a.cos() * rr, s.y + a.sin() * rr, YY_DIM);
    }
}

fn yy_draw_koi(pix: &mut YyPixels, size: f64, k: &mut YyKoi, pat: &YyPattern, fine: &mut Vec<u8>) {
    if pix.strip {
        let head = k.joints[0];
        let hx = head.x.floor() as i64;
        let hy = head.y.floor() as i64;
        let redraw = {
            let sp = &k.sprite;
            sp.px.is_empty() || hx != sp.hx || hy != sp.hy || k.flick > 0 || sp.flicked
        };
        if redraw {
            yy_draw_sprite(pix, size, k, pat);
        }
        let sp = &k.sprite;
        if sp.w > 0 {
            for (i, &t) in sp.px.iter().enumerate() {
                if t != YY_WATER {
                    pix.set(
                        sp.hx + sp.dx + (i % sp.w) as i64,
                        sp.hy + sp.dy + (i / sp.w) as i64,
                        t,
                    );
                }
            }
        }
        return;
    }

    let reach = (YY_HALF_BODY * size).ceil() + 2.0;
    let mut x0 = k.joints[0].x;
    let mut y0 = k.joints[0].y;
    let mut x1 = k.joints[0].x;
    let mut y1 = k.joints[0].y;
    for p in &k.joints {
        x0 = x0.min(p.x);
        x1 = x1.max(p.x);
        y0 = y0.min(p.y);
        y1 = y1.max(p.y);
    }
    let ox = x0.floor() - reach;
    let oy = y0.floor() - reach;
    let bw = (x1.ceil() + reach - ox) as usize + 1;
    let bh = (y1.ceil() + reach - oy) as usize + 1;
    fine.clear();
    fine.resize(bw * bh, YY_WATER);
    {
        let mut alone = YyPixels {
            px: fine.as_mut_slice(),
            w: bw,
            h: bh,
            strip: false,
            lap: 0,
        };
        let mut local = k.clone();
        for p in &mut local.joints {
            p.x -= ox;
            p.y -= oy;
        }
        yy_draw_shape(&mut alone, size, &local, pat, true);
        yy_close_gaps(alone.px, bw, pat.body);
        for (i, &t) in alone.px.iter().enumerate() {
            if t != YY_WATER {
                pix.set(ox as i64 + (i % bw) as i64, oy as i64 + (i / bw) as i64, t);
            }
        }
    }
    let j = k.joints;
    let head = (j[0].y - j[2].y).atan2(j[0].x - j[2].x);
    let r = YY_RADII[0] * size * 0.75;
    for side in [-1.0f64, 1.0] {
        let a = head + side * 1.1;
        pix.plot(j[0].x + a.cos() * r, j[0].y + a.sin() * r, YY_WATER);
    }
}

fn yy_draw_sprite(pix: &mut YyPixels, size: f64, k: &mut YyKoi, pat: &YyPattern) {
    let head = k.joints[0];
    let hx = head.x.floor();
    let hy = head.y.floor();
    let sx = hx + 0.5 - head.x;
    let sy = hy + 0.5 - head.y;
    let reach = (YY_HALF_BODY * size).ceil() + 1.0;
    let mut x0 = hx;
    let mut y0 = hy;
    let mut x1 = hx;
    let mut y1 = hy;
    for p in &k.joints {
        x0 = x0.min((p.x + sx).floor());
        x1 = x1.max((p.x + sx).floor());
        y0 = y0.min((p.y + sy).floor());
        y1 = y1.max((p.y + sy).floor());
    }
    let ox = x0 - reach;
    let oy = y0 - reach;
    let bw = (x1 - x0 + 2.0 * reach) as usize + 1;
    let bh = (y1 - y0 + 2.0 * reach) as usize + 1;
    let need = bw * bh;
    let mut px = std::mem::take(&mut k.sprite.px);
    px.clear();
    px.resize(need, YY_WATER);
    {
        let mut sprite = YyPixels {
            px: px.as_mut_slice(),
            w: bw,
            h: bh,
            strip: false,
            lap: 0,
        };
        let mut local = k.clone();
        for p in &mut local.joints {
            p.x += sx - ox;
            p.y += sy - oy;
        }
        yy_draw_shape(&mut sprite, size, &local, pat, false);
        yy_close_gaps(sprite.px, bw, pat.body);
        yy_add_strip_eyes(sprite.px, bw, (hx - ox) as i64, (hy - oy) as i64, pat.body);
    }
    k.sprite = YySprite {
        px,
        w: bw,
        hx: hx as i64,
        hy: hy as i64,
        dx: (ox - hx) as i64,
        dy: (oy - hy) as i64,
        flicked: k.flick > 0,
    };
    let _ = pix;
}

fn yy_close_gaps(px: &mut [u8], w: usize, fill: u8) {
    let h = px.len() / w.max(1);
    let koi = |px: &[u8], i: usize| px[i] != YY_WATER;
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if !koi(px, i)
                && ((x > 0 && x < w - 1 && koi(px, i - 1) && koi(px, i + 1))
                    || (y > 0 && y < h - 1 && koi(px, i - w) && koi(px, i + w)))
            {
                px[i] = fill;
            }
        }
    }
}

fn yy_add_strip_eyes(px: &mut [u8], w: usize, hx: i64, hy: i64, body: u8) {
    let h = (px.len() / w.max(1)) as i64;
    let ex = hx + 1;
    let mut e = hy;
    while e > 1 {
        if ex < w as i64
            && hy + e < h
            && px[((hy - e) * w as i64 + ex) as usize] == body
            && px[((hy + e) * w as i64 + ex) as usize] == body
        {
            px[((hy - e + 1) * w as i64 + ex) as usize] = YY_WATER;
            px[((hy + e - 1) * w as i64 + ex) as usize] = YY_WATER;
            return;
        }
        e -= 1;
    }
}

fn yy_draw_shape(pix: &mut YyPixels, size: f64, k: &YyKoi, pat: &YyPattern, swim: bool) {
    let mut j = k.joints;
    let mut wag = 0.5;
    if swim {
        wag = 0.6 * k.stroke;
        for i in 4..YY_JOINTS {
            let a = j[i - 1];
            let b = j[i];
            let dx = a.x - b.x;
            let dy = a.y - b.y;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > 0.0 {
                let f = (i - 3) as f64 / (YY_JOINTS - 4) as f64;
                let off = (k.phase - f * 2.5).sin() * f * f * k.stroke * 1.8 * size;
                j[i].x -= dy / dist * off;
                j[i].y += dx / dist * off;
            }
        }
    }
    if k.flick > 0 {
        let bend = yy_tail_bend(k) * k.flick_dir;
        let root = j[YY_JOINTS - 5];
        let prev = j[YY_JOINTS - 6];
        let (hx, hy) = (root.x - prev.x, root.y - prev.y);
        let dist = (hx * hx + hy * hy).sqrt();
        if dist > 0.0 {
            let (px, py) = (-hy / dist, hx / dist);
            for i in (YY_JOINTS - 5)..YY_JOINTS {
                let off = (i - (YY_JOINTS - 6)) as f64 / 5.0 * bend * size * 1.5;
                j[i].x += px * off;
                j[i].y += py * off;
            }
        }
    }

    let head = (j[0].y - j[2].y).atan2(j[0].x - j[2].x);
    let flap = (k.phase * 0.5).sin() * 0.25;
    for side in [-1.0f64, 1.0] {
        let a = head + std::f64::consts::PI + side * (1.25 + flap);
        for t in 0..3 {
            let off = (YY_RADII[2] + 0.6 + t as f64) * size;
            pix.fill(
                j[2].x + a.cos() * off,
                j[2].y + a.sin() * off,
                (1.5 - t as f64 * 0.35) * size,
                pat.body,
            );
        }
    }
    let back = (j[7].y - j[6].y).atan2(j[7].x - j[6].x);
    for side in [-1.0f64, 1.0] {
        let a = back + side * 1.9;
        pix.fill(
            j[7].x + a.cos() * 1.6 * size,
            j[7].y + a.sin() * 1.6 * size,
            0.8 * size,
            pat.body,
        );
    }
    let last = j[YY_JOINTS - 1];
    let before = j[YY_JOINTS - 2];
    let tail = (last.y - before.y).atan2(last.x - before.x) + (k.phase - 2.0).sin() * wag;
    pix.fill(
        last.x + tail.cos() * 1.2 * size,
        last.y + tail.sin() * 1.2 * size,
        0.75 * size,
        pat.body,
    );
    pix.fill(
        last.x + tail.cos() * 0.6 * size,
        last.y + tail.sin() * 0.6 * size,
        0.65 * size,
        pat.body,
    );

    for i in (0..YY_JOINTS).rev() {
        pix.fill(j[i].x, j[i].y, YY_RADII[i] * size, pat.body);
        if i > 0 {
            let r = (YY_RADII[i] + YY_RADII[i - 1]) / 2.0 * size;
            pix.fill(
                (j[i].x + j[i - 1].x) / 2.0,
                (j[i].y + j[i - 1].y) / 2.0,
                r,
                pat.body,
            );
        }
    }
    for i in (0..YY_JOINTS).rev() {
        let p = pat.back[i];
        if p != YY_WATER {
            pix.fill(j[i].x, j[i].y, YY_RADII[i] * size * 0.62, p);
        }
    }
}

fn yy_draw_lotus(pix: &mut YyPixels, pad: f64, cx: f64, cy: f64, outer: f64, inner: f64) {
    const PETALS: f64 = 6.0;
    let sector = std::f64::consts::TAU / PETALS;
    for (length, turn, tag) in [
        (pad * outer, 0.0, YY_INK),
        (pad * inner, std::f64::consts::PI / PETALS, YY_RED),
    ] {
        if length <= 0.0 {
            continue;
        }
        let r = length;
        let y_min = (cy - r).floor().max(0.0) as i64;
        let y_max = (cy + r).ceil().min(pix.h as f64 - 1.0) as i64;
        let x_min = (cx - r).floor().max(0.0) as i64;
        let x_max = (cx + r).ceil().min(pix.w as f64 - 1.0) as i64;
        for y in y_min..=y_max {
            let dy = (y as f64 + 0.5 - cy) / r;
            let dy2 = dy * dy;
            if dy2 > 1.0 {
                continue;
            }
            let row_off = y as usize * pix.w;
            for x in x_min..=x_max {
                let dx = (x as f64 + 0.5 - cx) / r;
                let d2 = dx * dx + dy2;
                if d2 > 1.0 {
                    continue;
                }
                let mut a = dy.atan2(dx) - turn;
                a -= (a / sector).round() * sector;
                let rad = d2.sqrt();
                let (sin_a, cos_a) = a.sin_cos();
                let along = rad * cos_a;
                let across = rad * sin_a;
                if along > 0.0 && along < 1.0 && across.abs() <= yy_petal_width(along) {
                    pix.px[row_off + x as usize] = tag;
                }
            }
        }
    }
    pix.fill(cx, cy, pad * inner * 0.35, YY_GOLD);
}

fn yy_span(text: String, style: (u8, u8), colors: &[Color; YY_TAG_COUNT]) -> Span<'static> {
    let mut span_style = Style::new();
    let mut any = false;
    if style.0 > 0 {
        span_style = span_style.fg(colors[style.0 as usize]);
        any = true;
    }
    if style.1 > 0 {
        span_style = span_style.bg(colors[style.1 as usize]);
        any = true;
    }
    if any {
        Span::styled(text, span_style)
    } else {
        Span::raw(text)
    }
}

fn sextant_rune(p: u8) -> char {
    match p {
        0 => ' ',
        21 => '▌',
        42 => '▐',
        63 => '█',
        _ => {
            let mut r = 0x1FB00 + p as u32 - 1;
            if p > 21 {
                r -= 1;
            }
            if p > 42 {
                r -= 1;
            }
            char::from_u32(r).unwrap_or(' ')
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fft_finds_a_sine_wave() {
        let mut spectrum = Spectrum::new(FFT_SMALL, DEFAULT_BANDS);
        let samples: Vec<f64> = (0..FFT_SMALL)
            .map(|i| (2.0 * std::f64::consts::PI * 440.0 * i as f64 / SAMPLE_RATE).sin())
            .collect();
        let mut out = vec![0.0; DEFAULT_BANDS];
        spectrum.analyze(&samples, &mut out);
        assert!(out[3] > out[0], "expected 440 Hz in band 3: {out:?}");
    }

    #[test]
    fn silence_decays() {
        let mut spectrum = Spectrum::new(FFT_SMALL, DEFAULT_BANDS);
        let samples: Vec<f64> = (0..FFT_SMALL)
            .map(|i| (2.0 * std::f64::consts::PI * 440.0 * i as f64 / SAMPLE_RATE).sin())
            .collect();
        let mut out = vec![0.0; DEFAULT_BANDS];
        spectrum.analyze(&samples, &mut out);
        spectrum.analyze(&vec![0.0; FFT_SMALL], &mut out);
        assert!(out[3] < 1.0);
    }

    #[test]
    fn band_layout_fills_width() {
        assert_eq!(band_layout(10, 20), (10, 9));
        assert_eq!(band_layout(10, 5), (5, 0));
        let widths: Vec<usize> = (0..10).map(|b| band_width(10, b, 20)).collect();
        let gaps: usize = (0..10).map(|b| usize::from(band_gap(10, b, 20))).sum();
        assert_eq!(widths.iter().sum::<usize>() + gaps, 20);
    }

    #[test]
    fn every_mode_renders_exact_size() {
        let mut vis = Visualizer::new();
        vis.enabled = true;
        for i in 0..vis.bands_len() {
            vis.set_band(i, 0.4 + 0.05 * i as f64);
        }
        for mode in 0..MODE_NAMES.len() {
            vis.mode = mode;
            let lines = vis.render(40, 8, Color::Cyan);
            assert_eq!(lines.len(), 8, "mode {mode}");
            assert!(lines.iter().all(|l| l.width() <= 40));
            // Theme colours only: the terminal palette decides the shades.
            for span in lines.iter().flat_map(|l| l.spans.iter()) {
                assert!(
                    !matches!(span.style.fg, Some(Color::Rgb(..))),
                    "mode {} pins an RGB colour",
                    MODE_NAMES[mode]
                );
            }
        }
    }

    #[test]
    fn spectrum_tiers_follow_the_theme() {
        let colors = tier_colors(Color::Magenta);
        assert_eq!(colors[0], Color::Magenta);
        assert_eq!(colors[1], Color::LightYellow);
        assert_eq!(colors[2], Color::LightRed);
    }

    #[test]
    fn tap_captures_samples_when_available() {
        let mut tap = AudioTap::start();
        if !tap.available {
            return; // pulse/PipeWire tools are optional
        }
        thread::sleep(Duration::from_millis(250));
        let samples = tap.samples(1024);
        assert!(!samples.is_empty(), "parec produced no frames");
        assert_eq!(samples[0].len(), 2);
        tap.stop();
    }

    #[test]
    fn modes_cycle() {
        let mut vis = Visualizer::new();
        for _ in 0..MODE_NAMES.len() {
            vis.next_mode();
        }
        assert_eq!(vis.mode, 0);
    }

    #[test]
    fn cliamp_drivers_render_after_ticks() {
        let mut vis = Visualizer::new();
        vis.enabled = true;
        vis.last_cols = 60;
        vis.last_rows = 10;
        for mode in 20..MODE_NAMES.len() {
            vis.mode = mode;
            for i in 0..vis.bands_len() {
                vis.set_band(i, 0.35 + 0.05 * (i % 5) as f64);
            }
            for frame in 0..120 {
                vis.advance_driver(frame, true, 0.05);
            }
            let lines = vis.render(60, 10, Color::Cyan);
            assert_eq!(lines.len(), 10, "mode {}", MODE_NAMES[mode]);
            assert!(lines.iter().all(|l| l.width() <= 60));
            let text: String = lines
                .iter()
                .flat_map(|line| line.spans.iter())
                .map(|span| span.content.as_ref())
                .collect();
            assert!(
                text.chars().any(|c| c != ' '),
                "mode {} rendered blank",
                MODE_NAMES[mode]
            );
        }
    }

    #[test]
    fn yin_yang_strip_track_renders() {
        let mut vis = Visualizer::new();
        vis.enabled = true;
        vis.mode = 31;
        for i in 0..vis.bands_len() {
            vis.set_band(i, 0.6);
        }
        // A very wide panel takes the strip layout: an S-curve across it.
        vis.render(100, 10, Color::Cyan);
        for frame in 0..200 {
            vis.advance_driver(frame, true, 0.05);
        }
        let lines = vis.render(100, 10, Color::Cyan);
        assert_eq!(lines.len(), 10);
        assert!(lines.iter().all(|l| l.width() <= 100));
        assert!(lines
            .iter()
            .any(|l| l.spans.iter().any(|s| s.content.chars().any(|c| c != ' '))));
    }
}
