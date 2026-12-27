mod cap;
pub(crate) mod season;

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, ContentMask, Context, IntoElement, Pixels, Render, RenderImage, Size, Styled,
    Task, Window, canvas, fill, point, px, size,
};
use rand::RngExt;

use crate::frame_grid;
use crate::theme_colors::Colors;
pub use cap::Cap;

const AREA_PER_FLAKE: f32 = 12_700.;
const MAX_FLAKES: usize = 400;
const EDGE: f32 = 8.;
const FADE_IN_PER_SECOND: f32 = 1.4;
const FADE_OUT_PER_SECOND: f32 = 0.8;
const LONGEST_STEP: f32 = 0.1;
const HIDDEN_AFTER: Duration = Duration::from_secs(1);
const HIDDEN_POLL: Duration = Duration::from_millis(250);
const SEASON_CHECK: Duration = Duration::from_secs(30);
const MAX_OPACITY: f32 = 0.9;

struct Flake {
    x: f32,
    y: f32,
    near: f32,
    phase: f32,
    sway: f32,
}

impl Flake {
    fn random() -> Self {
        let mut rng = rand::rng();
        Self {
            x: rng.random(),
            y: rng.random(),
            near: rng.random::<f32>().powf(1.4),
            phase: rng.random_range(0. ..std::f32::consts::TAU),
            sway: rng.random_range(0.5..1.2),
        }
    }

    fn advance(&mut self, time: f32, dt: f32, viewport: Size<f32>) {
        let fall = 19.5 + 53.8 * self.near;
        let drift = 7.2 * (0.4 + 0.6 * self.near) + 11.3 * (time * self.sway + self.phase).sin();
        self.x = (self.x + drift * dt / (viewport.width + EDGE * 2.)).rem_euclid(1.);
        self.y += fall * dt / (viewport.height + EDGE * 2.);
        if self.y >= 1. {
            self.y = self.y.fract();
            self.x = rand::rng().random();
        }
    }

    fn radius(&self) -> f32 {
        1.33 + 2.87 * self.near * self.near
    }

    fn opacity(&self) -> f32 {
        0.42 + 0.55 * self.near
    }
}

pub struct SnowView {
    flakes: Vec<Flake>,
    viewport: Size<f32>,
    falling: bool,
    presence: f32,
    time: f32,
    last_tick: Instant,
    painted_at: Instant,
    frames: Option<Task<()>>,
    cap: Option<Arc<RenderImage>>,
    in_season: bool,
    season_checked: Instant,
}

impl SnowView {
    pub fn new(_: &mut Context<Self>) -> Self {
        Self {
            flakes: Vec::new(),
            viewport: size(0., 0.),
            falling: false,
            presence: 0.,
            time: 0.,
            last_tick: Instant::now(),
            painted_at: Instant::now(),
            frames: None,
            cap: None,
            in_season: season::today(),
            season_checked: Instant::now(),
        }
    }

    pub fn in_season(&self) -> bool {
        self.in_season
    }

    pub fn refresh_season(&mut self) {
        if self.season_checked.elapsed() >= SEASON_CHECK {
            self.season_checked = Instant::now();
            self.in_season = season::today();
        }
    }

    pub fn set_falling(&mut self, falling: bool, cx: &mut Context<Self>) {
        self.falling = falling;
        if cx.reduce_motion() {
            self.presence = if falling { 1. } else { 0. };
            self.frames = None;
            return;
        }
        if self.frames.is_some() || (!falling && self.presence <= 0.) {
            return;
        }
        self.last_tick = Instant::now();
        self.painted_at = self.last_tick;
        self.frames = Some(cx.spawn(async move |this, cx| {
            while let Ok(Some(wait)) = this.update(cx, |view, cx| view.tick(cx)) {
                cx.background_executor().timer(wait).await;
            }
        }));
    }

    pub fn clear(&mut self) {
        self.falling = false;
        self.presence = 0.;
        self.frames = None;
    }

    pub fn cap(&mut self) -> Option<Cap> {
        (self.presence > 0.).then(|| Cap {
            image: self.cap.get_or_insert_with(cap::bake).clone(),
            opacity: self.presence,
        })
    }

    fn tick(&mut self, cx: &mut Context<Self>) -> Option<Duration> {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;
        self.presence = if self.falling {
            (self.presence + dt * FADE_IN_PER_SECOND).min(1.)
        } else {
            (self.presence - dt * FADE_OUT_PER_SECOND).max(0.)
        };
        cx.notify();
        if !self.falling && self.presence <= 0. {
            self.frames = None;
            return None;
        }
        if now.duration_since(self.painted_at) > HIDDEN_AFTER {
            return Some(HIDDEN_POLL);
        }
        let area = self.viewport.width * self.viewport.height;
        let count = ((area / AREA_PER_FLAKE).round() as usize).min(MAX_FLAKES);
        if count != self.flakes.len() {
            self.flakes.resize_with(count, Flake::random);
        }
        let dt = dt.min(LONGEST_STEP);
        self.time += dt;
        for flake in &mut self.flakes {
            flake.advance(self.time, dt, self.viewport);
        }
        Some(frame_grid::wait(frame_grid::FAST, Duration::ZERO))
    }

    fn paint(&self, clip: Bounds<Pixels>, on_light: bool, window: &mut Window) {
        let scale = window.scale_factor();
        for flake in &self.flakes {
            let radius = flake.radius();
            let x = flake.x * (self.viewport.width + EDGE * 2.) - EDGE - radius;
            let y = flake.y * (self.viewport.height + EDGE * 2.) - EDGE - radius;
            let side = px((radius * 2. * scale).round().max(1.) / scale);
            let (left, top) = ((x * scale).floor(), (y * scale).floor());
            let at = |dx: f32, dy: f32| {
                Bounds::new(
                    point(px((left + dx) / scale), px((top + dy) / scale)),
                    size(side, side),
                )
            };
            if !at(0., 0.).dilate(px(2.)).intersects(&clip) {
                continue;
            }
            let opacity = flake.opacity() * self.presence;
            if on_light {
                window.paint_quad(
                    fill(
                        at(0., scale.round()).dilate(px(0.5)),
                        gpui::black().opacity(opacity * 0.2),
                    )
                    .corner_radii(side / 2. + px(0.5)),
                );
            }
            let clear = 1. - opacity.min(MAX_OPACITY);
            let (fx, fy) = (x * scale - left, y * scale - top);
            for (dx, dy, share) in [
                (0., 0., (1. - fx) * (1. - fy)),
                (1., 0., fx * (1. - fy)),
                (0., 1., (1. - fx) * fy),
                (1., 1., fx * fy),
            ] {
                if share < 0.02 {
                    continue;
                }
                window.paint_quad(
                    fill(at(dx, dy), gpui::white().opacity(1. - clear.powf(share)))
                        .corner_radii(side / 2.),
                );
            }
        }
    }
}

fn on_light_background(cx: &App) -> bool {
    Colors::foreground(cx).l < 0.5
}

impl Render for SnowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.viewport = window.viewport_size().map(f32::from);
        let on_light = on_light_background(cx);
        let measure = cx.entity();
        let entity = cx.entity();
        canvas(
            move |_, _, cx| measure.update(cx, |this, _| this.painted_at = Instant::now()),
            move |bounds, (), window, cx| {
                let snow = entity.read(cx);
                if snow.frames.is_none() {
                    return;
                }
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    snow.paint(bounds, on_light, window);
                });
            },
        )
        .size_full()
    }
}
