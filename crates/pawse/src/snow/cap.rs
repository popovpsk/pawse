use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::{Div, ObjectFit, ParentElement, RenderImage, Styled, StyledImage, div, img, px};

const COVER: f32 = 893.;
const ABOVE: f32 = 40.;
const BELOW: f32 = 34.;
const RIM: f32 = 5.;
const INSET: f32 = 5.;
const CLEARANCE: f32 = 2.;
const RASTER_WIDTH: u32 = 1_600;
const SNOW: [f32; 3] = [251., 253., 255.];
const SHADE: [f32; 3] = [185., 202., 222.];

#[derive(Clone)]
pub struct Cap {
    pub image: Arc<RenderImage>,
    pub opacity: f32,
}

impl Cap {
    pub fn over(cap: Option<&Cap>, cover: Div, w: f32, h: f32, room: f32) -> Div {
        let Some(cap) = cap else {
            return cover;
        };
        let unit = (w / COVER).min((room - CLEARANCE) / ABOVE);
        div()
            .relative()
            .w(px(w))
            .h(px(h))
            .child(cover)
            .when(w > INSET * 2. && unit > 0., |d| {
                d.child(
                    img(cap.image.clone())
                        .absolute()
                        .left(px(INSET))
                        .top(px(-ABOVE * unit))
                        .w(px(w - INSET * 2.))
                        .h(px((ABOVE + BELOW) * unit))
                        .object_fit(ObjectFit::Fill)
                        .opacity(cap.opacity),
                )
            })
    }
}

fn top(u: f32) -> f32 {
    let end = 1. - (u.min(1. - u) * 14.).min(1.);
    let rounded = (1. - end * end).max(0.).sqrt();
    rounded * (24. + 9. * (u * 9. + 1.).sin() + 5. * (u * 23.).sin())
}

fn bottom(u: f32) -> f32 {
    let drip = 11. * (u * 31.).sin() + 8. * (u * 17. + 2.).sin();
    6. + drip.max(0.) * (u.min(1. - u) * 9.).min(1.)
}

pub fn bake() -> Arc<RenderImage> {
    let unit = RASTER_WIDTH as f32 / COVER;
    let height = ((ABOVE + BELOW) * unit).ceil() as u32;
    let mut raster = image::RgbaImage::new(RASTER_WIDTH, height);
    for x in 0..RASTER_WIDTH {
        let u = (x as f32 + 0.5) / RASTER_WIDTH as f32;
        let from = (ABOVE - top(u)) * unit;
        let snow_to = (ABOVE + bottom(u)) * unit;
        let shade_to = snow_to + RIM * unit;
        for y in 0..height {
            let covered = |to: f32| (to.min(y as f32 + 1.) - from.max(y as f32)).clamp(0., 1.);
            let whole = covered(shade_to);
            let mix = if whole > 0. {
                covered(snow_to) / whole
            } else if (y as f32) < from {
                1.
            } else {
                0.
            };
            let channel = |i: usize| (SHADE[i] + (SNOW[i] - SHADE[i]) * mix).round() as u8;
            let bgra = [
                channel(2),
                channel(1),
                channel(0),
                (whole * 255.).round() as u8,
            ];
            raster.put_pixel(x, y, image::Rgba(bgra));
        }
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(raster)]))
}

#[cfg(test)]
mod tests {
    use super::{ABOVE, BELOW, RIM, bottom, top};

    #[test]
    fn the_cap_stays_inside_its_raster() {
        for step in 0..=1_000 {
            let u = step as f32 / 1_000.;
            assert!((0. ..ABOVE).contains(&top(u)), "{u}");
            assert!((0. ..BELOW).contains(&(bottom(u) + RIM)), "{u}");
        }
    }
}
