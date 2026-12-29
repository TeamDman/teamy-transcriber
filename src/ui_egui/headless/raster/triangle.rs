// Adapted from TeamDman's teamy-git-raster (a14fa68), MPL-2.0.
use super::texture::Texture;
use eframe::egui::epaint::Color32;
use eframe::egui::epaint::ColorImage;
use eframe::egui::epaint::Pos2;
use eframe::egui::epaint::Rect;
use eframe::egui::epaint::Vertex;
use eframe::egui::epaint::pos2;
use std::array;

type Point = [f64; 2];

fn subpixel(p: Pos2) -> Point {
    [p.x, p.y].map(|value| (f64::from(value) * 256.).round() / 256.)
}

fn edge([ax, ay]: Point, [bx, by]: Point, [px, py]: Point) -> f64 {
    (bx - ax) * (py - ay) - (by - ay) * (px - ax)
}

#[expect(
    clippy::float_cmp,
    reason = "Exact top-left fill rule on quantized subpixel positions"
)]
fn inclusive([ax, ay]: Point, [bx, by]: Point) -> bool {
    by < ay || (ay == by && bx > ax)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Barycentric color channels lie between 0 and 255"
)]
fn shade(vertex: &[Vertex; 3], weights: [f32; 3], texture: &Texture) -> Color32 {
    let [a, b, c] = vertex;
    let [wa, wb, wc] = weights;
    let color = if a.color == b.color && a.color == c.color {
        a.color
    } else {
        let [red, green, blue, alpha] = [0, 1, 2, 3].map(|i| {
            (f32::from(a.color[i]) * wa + f32::from(b.color[i]) * wb + f32::from(c.color[i]) * wc)
                .round() as u8
        });
        Color32::from_rgba_premultiplied(red, green, blue, alpha)
    };
    let uv = pos2(
        a.uv.x * wa + b.uv.x * wb + c.uv.x * wc,
        a.uv.y * wa + b.uv.y * wb + c.uv.y * wc,
    );
    color * texture.sample(uv)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Clamped physical pixel bounds fit u16 and weights are normalized"
)]
pub(super) fn draw(
    canvas: &mut ColorImage,
    clip: Rect,
    texture: &Texture,
    mut vertices: [Vertex; 3],
) {
    let [width, height] = canvas.size;
    let mut points = vertices.map(|vertex| subpixel(vertex.pos));
    let area = edge(points[0], points[1], points[2]);
    if area == 0. || !area.is_finite() {
        return;
    }
    if area < 0. {
        vertices.swap(0, 1);
        points.swap(0, 1);
    }
    let [first, second, third] = points;
    let bounds = Rect::from_points(&vertices.map(|vertex| vertex.pos));
    let x0 = (clip.min.x.round() as u16).max(bounds.min.x.floor() as u16);
    let y0 = (clip.min.y.round() as u16).max(bounds.min.y.floor() as u16);
    let x1 = (clip.max.x.round() as u16)
        .min(bounds.max.x.ceil() as u16)
        .min(width as u16);
    let y1 = (clip.max.y.round() as u16)
        .min(bounds.max.y.ceil() as u16)
        .min(height as u16);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    // Sample pixel centers. Opposite directions have opposite inclusion so
    // a shared diagonal never doubles the opacity of a translucent rectangle.
    let edges = [(second, third), (third, first), (first, second)];
    let closed = edges.map(|(p, q)| inclusive(p, q));
    let flat = vertices
        .iter()
        .all(|vertex| vertex.color == vertices[0].color && vertex.uv == vertices[0].uv)
        .then(|| vertices[0].color * texture.sample(vertices[0].uv));
    let dx = edges.map(|(p, q)| p[1] - q[1]);
    for y in y0..y1 {
        let start = usize::from(y) * width;
        let row = &mut canvas.pixels[start + usize::from(x0)..start + usize::from(x1)];
        let origin = [f64::from(x0) + 0.5, f64::from(y) + 0.5];
        let mut distances = edges.map(|(p, q)| edge(p, q, origin));
        for pixel in row {
            if (0..3).all(|i| distances[i] > 0. || (distances[i] == 0. && closed[i])) {
                let source = flat.unwrap_or_else(|| {
                    shade(
                        &vertices,
                        distances.map(|t| (t / area.abs()) as f32),
                        texture,
                    )
                });
                *pixel = if source.a() == 255 {
                    source
                } else {
                    // The inlinable Color32 operations give the same source-over
                    // blend even when the rest of egui is a debug build.
                    pixel.gamma_multiply_u8(255 - source.a()) + source
                };
            }
            distances = array::from_fn(|i| distances[i] + dx[i]);
        }
    }
}
