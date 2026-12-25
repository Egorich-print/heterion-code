//! Visual tokens shared with the Heterion Router desktop shell.
//!
//! Mirrors the working palette of `heterion-router/desktop/gpui/src/theme.rs`
//! (dark monochrome, hairline rules, 3px corners, point-signal colors).

#![allow(dead_code)]

use gpui::{Hsla, prelude::*, rgb, rgba};

fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn bg() -> Hsla {
    color(0x0b0b0b)
}
pub fn raised() -> Hsla {
    color(0x171717)
}
pub fn selected() -> Hsla {
    color(0x292929)
}
pub fn rule() -> Hsla {
    color(0x303030)
}
pub fn control() -> Hsla {
    color(0x797979)
}
pub fn paper() -> Hsla {
    color(0xf5f5f5)
}
pub fn muted() -> Hsla {
    color(0xa3a3a3)
}

/// Only for confirmed success of a specific request, never generic availability.
pub fn signal() -> Hsla {
    color(0xc6ff00)
}
pub fn pending() -> Hsla {
    color(0x62ccfa)
}
pub fn limit() -> Hsla {
    color(0xffb45d)
}
pub fn failure() -> Hsla {
    color(0xff786d)
}
pub fn accent() -> Hsla {
    color(0x4f8cff)
}
pub fn accent_faint() -> Hsla {
    rgba(0x4f8cff33).into()
}
pub fn bad_faint() -> Hsla {
    failure().opacity(0.12)
}

/// Two-ring keyboard focus marker used by the Router GPUI widgets.
pub fn focus_ring() -> Vec<gpui::BoxShadow> {
    [(paper(), 3.0), (bg(), 1.5)]
        .into_iter()
        .map(|(color, spread)| gpui::BoxShadow {
            color,
            offset: gpui::point(gpui::px(0.), gpui::px(0.)),
            blur_radius: gpui::px(0.),
            spread_radius: gpui::px(spread),
        })
        .collect()
}

pub const SIDEBAR_WIDTH: f32 = 192.0;
pub const RADIUS: f32 = 3.0;
pub const MONO_FAMILY: &str = "SF Mono";

/// Stroked 16x16 line icons — no icon font, SVG parser, or extra runtime memory.
pub fn nav_icon(kind: &str, active: bool) -> impl gpui::IntoElement {
    let strokes: &'static [&[(u8, u8)]] = match kind {
        "stream" => &[&[(2, 3), (7, 8), (2, 13)], &[(8, 13), (15, 13)]],
        "focus" => &[&[(2, 8), (14, 8)], &[(9, 3), (14, 8), (9, 13)]],
        "bottom" => &[
            &[(8, 2), (8, 13)],
            &[(4, 9), (8, 13), (12, 9)],
            &[(2, 15), (14, 15)],
        ],
        "exit" => &[
            &[(8, 2), (2, 2), (2, 14), (8, 14)],
            &[(6, 8), (15, 8)],
            &[(11, 4), (15, 8), (11, 12)],
        ],
        _ => &[&[(3, 8), (13, 8)], &[(8, 3), (8, 13)]],
    };
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let mut path = gpui::PathBuilder::stroke(gpui::px(1.4));
            for stroke in strokes {
                for (index, &(x, y)) in stroke.iter().enumerate() {
                    let p = bounds.origin + gpui::point(gpui::px(x as f32), gpui::px(y as f32));
                    if index == 0 {
                        path.move_to(p);
                    } else {
                        path.line_to(p);
                    }
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, if active { paper() } else { muted() });
            }
        },
    )
    .size(gpui::px(16.))
    .flex_none()
}
