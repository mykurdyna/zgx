//! ClearType on Windows (`text::set_cleartype`): a glyph's red, green and
//! blue covered apart over the opaque window, in or out of a rounded panel
//! it lies wholly inside, and by their mean where subpixels can't be blended
//! apart (a faded layer).
#![cfg(target_os = "windows")]
use zgx::scene::*;
use zgx_gpu::{GpuRenderer, text, text::FontData};

const GEIST: &[u8] = include_bytes!("fonts/GeistVariable-subset.ttf");
const SIZE: (u32, u32) = (160, 40);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Place {
    Window,
    RoundedPanel,
    FadedLayer,
}

fn drawn(place: Place) -> Vec<u8> {
    let mut gpu = GpuRenderer::new(SIZE.0, SIZE.1).expect("a GPU adapter");
    gpu.set_scale_factor(1.);
    gpu.set_background(Color(255, 255, 255, 255));
    FontData::new(GEIST.to_vec())
        .unwrap()
        .install(&mut gpu.text_system().borrow_mut());
    let mut scene = Scene::new(SIZE.0 as f32, SIZE.1 as f32);
    gpu.install_text(&mut scene);
    let panel = scene.append(
        scene.root(),
        NodeKind::Panel {
            layout: Layout::Column,
            quad: QuadStyle {
                fill: match place {
                    Place::FadedLayer => Color(255, 255, 255, 255),
                    _ => Color(0, 0, 0, 0),
                },
                radius: if place == Place::RoundedPanel { 8. } else { 0. },
                ..Default::default()
            },
        },
        Style {
            clip: place == Place::RoundedPanel,
            width: Some(SIZE.0 as f32),
            height: Some(SIZE.1 as f32),
            padding: 12.,
            ..Default::default()
        },
    );
    if place == Place::FadedLayer {
        scene.set_effects(
            panel,
            Effects {
                opacity: 0.5,
                ..Default::default()
            },
        );
        scene.append(
            panel,
            NodeKind::Rect(Color(250, 250, 250, 255)),
            Style {
                width: Some(4.),
                height: Some(4.),
                ..Default::default()
            },
        );
    }
    let node = scene.append(
        panel,
        NodeKind::Text {
            text: "Retained views".into(),
            font_size: 14.,
            color: Color(0, 0, 0, 255),
        },
        Style::default(),
    );
    scene.set_font(
        node,
        zgx::text_layout::FontStyle {
            family: "Geist".into(),
            ..Default::default()
        },
    );
    let damage = scene.flush().damage;
    gpu.render(&scene, &damage).unwrap();
    gpu.readback().unwrap()
}

/// How far each pixel's channels stand apart, and how much ink there is,
/// inside the panel's edge.
fn colour_and_ink(pixels: &[u8]) -> (u32, f64) {
    let mut most = 0;
    let mut ink = 0.;
    for (at, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (at as u32 % SIZE.0, at as u32 / SIZE.0);
        if !(8..SIZE.0 - 8).contains(&x) || !(8..SIZE.1 - 8).contains(&y) {
            continue;
        }
        let [r, g, b, _] = pixel.map(u32::from);
        most = most.max(r.max(g).max(b) - r.min(g).min(b));
        ink += 255. - f64::from(r + g + b) / 3.;
    }
    (most, ink)
}

#[test]
fn a_glyphs_subpixels_are_covered_apart_and_weigh_what_greyscale_does() {
    let grey = colour_and_ink(&drawn(Place::Window));
    assert_eq!(grey.0, 0, "off by default: greyscale");
    text::set_cleartype(true);
    if text::cleartype().is_none() {
        return;
    }
    let clear = colour_and_ink(&drawn(Place::Window));
    assert!(clear.0 > 40, "colour fringes: {}", clear.0);
    assert!(
        (clear.1 / grey.1 - 1.).abs() < 0.06,
        "ink {} against {}",
        clear.1,
        grey.1
    );
    let panel = colour_and_ink(&drawn(Place::RoundedPanel));
    assert!(panel.0 > 40, "in a rounded panel: {}", panel.0);
    let faded = colour_and_ink(&drawn(Place::FadedLayer));
    assert_eq!(faded.0, 0, "a faded layer's text is greyscale");
    assert!(faded.1 > 0.);
}
