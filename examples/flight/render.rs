//! Drawing the world: a small 3D renderer of flat polygons.
//!
//! Each polygon is moved into the camera's view, cut off where it passes
//! behind the camera, projected onto the screen and filled row by row. There
//! is no depth buffer: the sky comes first, then the ground, then the things
//! above it from far to near (the painter's algorithm). Faces that point away
//! from the camera are skipped, which is enough to draw a convex object right.
//! Fog fades everything far away into the color of the horizon.
//!
//! It draws on any `embedded-graphics` target, through `fill_solid` only, one
//! row of pixels at a time.

use alloc::{format, string::String, vec::Vec};

use embedded_graphics::{
    mono_font::{
        MonoFont, MonoTextStyle,
        ascii::{FONT_6X10, FONT_9X15_BOLD, FONT_10X20},
    },
    pixelcolor::Rgb888,
    prelude::*,
    primitives::Rectangle,
    text::{Alignment, Text},
};
use libm::{ceilf, cosf, floorf, sinf};

use crate::game::{
    Block, CORRIDOR, Game, Kind, Mode, Part, Piece, RESTART_DELAY, SHIP_FACES, Vec3,
};

/// The screen, in pixels.
const WIDTH: i32 = 320;
const HEIGHT: i32 = 240;
/// Distance from the eye to the screen, in pixels: 77° from left to right.
const FOCAL: f32 = 200.0;
/// Closer to the camera than this, polygons are cut off.
const NEAR: f32 = 0.2;
/// More corners than any polygon has, after cutting.
const MAX_POINTS: usize = 24;

/// The camera's distance behind the ship.
const CAMERA_BEHIND: f32 = 8.5;
/// Looking down a little, in radians.
const CAMERA_PITCH: f32 = 0.17;

/// The direction the light comes from (length 1).
const LIGHT: Vec3 = Vec3::new(-0.45, 0.8, -0.4);
/// The light in the shadow, as part of full light.
const AMBIENT: f32 = 0.4;

/// The color of the sky at the horizon, and of the fog.
const HORIZON: Rgb888 = Rgb888::new(240, 130, 100);
const SKY_TOP: Rgb888 = Rgb888::new(24, 14, 58);
/// Fog starts at this distance from the camera, and hides everything at the
/// second one.
const FOG: (f32, f32) = (25.0, 100.0);
/// The sky's bands of color are drawn this far away. Each ends at a height
/// at that distance.
const SKY_DISTANCE: f32 = 500.0;
const SKY: [(f32, Rgb888); 7] = [
    (10.0, HORIZON),
    (25.0, Rgb888::new(222, 104, 108)),
    (45.0, Rgb888::new(190, 80, 118)),
    (70.0, Rgb888::new(140, 58, 122)),
    (105.0, Rgb888::new(92, 40, 110)),
    (150.0, Rgb888::new(52, 26, 86)),
    (400.0, SKY_TOP),
];
const SUN: Rgb888 = Rgb888::new(255, 214, 120);

/// The ground is a checkerboard of tiles this size, up to this distance.
const TILE: f32 = 4.0;
const GROUND_FAR: f32 = 100.0;
const CORRIDOR_TILES: [Rgb888; 2] = [Rgb888::new(58, 34, 100), Rgb888::new(78, 46, 126)];
const OUTSIDE_TILES: [Rgb888; 2] = [Rgb888::new(34, 22, 62), Rgb888::new(44, 30, 78)];
const CORRIDOR_EDGE: Rgb888 = Rgb888::new(255, 70, 200);
/// Far away, tiles get thinner than a pixel and would flicker. So their two
/// colors become one between these two distances.
const CHECKER_FADE: (f32, f32) = (22.0, 50.0);
const SHADOW: Rgb888 = Rgb888::new(18, 8, 34);

const PILLAR: Rgb888 = Rgb888::new(40, 200, 225);
const FLOATER: Rgb888 = Rgb888::new(140, 230, 90);
const WALL: Rgb888 = Rgb888::new(240, 110, 60);
const CRYSTAL: Rgb888 = Rgb888::new(255, 240, 110);
const HULL: Rgb888 = Rgb888::new(235, 235, 245);
const DECK: Rgb888 = Rgb888::new(60, 140, 255);
const BELLY: Rgb888 = Rgb888::new(110, 110, 130);
const FLAME: [Rgb888; 2] = [Rgb888::new(255, 140, 30), Rgb888::new(255, 240, 160)];

/// The corners of each face of a box: bit 0 of a corner's number picks the
/// x of `max` instead of `min`, bit 1 the y, bit 2 the z.
const BOX_FACES: [[usize; 4]; 6] = [
    [0, 2, 6, 4],
    [1, 3, 7, 5],
    [0, 1, 5, 4],
    [2, 3, 7, 6],
    [0, 1, 3, 2],
    [4, 5, 7, 6],
];

/// Draw everything: the world, then the score and messages on top.
pub fn draw<D: DrawTarget<Color = Rgb888>>(target: &mut D, game: &Game, fps: u32) {
    let camera = Camera::behind(game);
    draw_sky(target, &camera);
    draw_ground(target, &camera);
    draw_shadows(target, &camera, game);
    draw_things(target, &camera, game);
    draw_text(target, game, fps);
}

struct Camera {
    position: Vec3,
    right: Vec3,
    up: Vec3,
    forward: Vec3,
}

impl Camera {
    /// Behind the ship, following it part of the way, and leaning with it.
    fn behind(game: &Game) -> Self {
        let ship = game.ship;
        let shake = game.shake();
        let position = Vec3::new(
            ship.x * 0.8 + shake * sinf(game.time * 61.0),
            // Always well above the ship, or it would be seen edge-on.
            ship.y * 0.85 + 3.6 + shake * cosf(game.time * 47.0),
            ship.z - CAMERA_BEHIND,
        );
        let roll = game.bank() * 0.3;

        let forward = Vec3::new(0.0, -sinf(CAMERA_PITCH), cosf(CAMERA_PITCH));
        let up = Vec3::new(0.0, cosf(CAMERA_PITCH), sinf(CAMERA_PITCH));
        let right = Vec3::new(1.0, 0.0, 0.0);
        let (sin, cos) = (sinf(roll), cosf(roll));
        Self {
            position,
            right: right * cos - up * sin,
            up: up * cos + right * sin,
            forward,
        }
    }

    /// A point as the camera sees it: x to the right, y up, z straight ahead.
    fn view(&self, point: Vec3) -> Vec3 {
        let offset = point - self.position;
        Vec3::new(
            offset.dot(self.right),
            offset.dot(self.up),
            offset.dot(self.forward),
        )
    }

    /// How far ahead of the camera a point is.
    fn depth(&self, point: Vec3) -> f32 {
        (point - self.position).dot(self.forward)
    }
}

/// Draw a flat, convex polygon in one color.
fn draw_polygon<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    camera: &Camera,
    points: &[Vec3],
    color: Rgb888,
) {
    let mut screen = [(0.0, 0.0); MAX_POINTS];
    let mut count = 0;
    let mut add = |point: Vec3| {
        if count < MAX_POINTS {
            let x = WIDTH as f32 / 2.0 + FOCAL * point.x / point.z;
            let y = HEIGHT as f32 / 2.0 - FOCAL * point.y / point.z;
            screen[count] = (x, y);
            count += 1;
        }
    };
    // Cut off the part closer than NEAR, edge by edge.
    let Some(&last) = points.last() else { return };
    let mut previous = camera.view(last);
    for &point in points {
        let current = camera.view(point);
        if (previous.z >= NEAR) != (current.z >= NEAR) {
            let t = (NEAR - previous.z) / (current.z - previous.z);
            add(previous + (current - previous) * t);
        }
        if current.z >= NEAR {
            add(current);
        }
        previous = current;
    }
    if count >= 3 {
        fill_polygon(target, &screen[..count], color);
    }
}

/// Fill a convex polygon given in screen coordinates. A pixel belongs to it
/// if its center is inside, so polygons that share an edge neither overlap
/// nor leave a gap.
fn fill_polygon<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    points: &[(f32, f32)],
    color: Rgb888,
) {
    let (mut top, mut bottom) = (f32::MAX, f32::MIN);
    for &(_, y) in points {
        top = top.min(y);
        bottom = bottom.max(y);
    }
    let first_row = (ceilf(top - 0.5) as i32).max(0);
    let end_row = (ceilf(bottom - 0.5) as i32).min(HEIGHT);
    for row in first_row..end_row {
        let y = row as f32 + 0.5;
        let (mut left, mut right) = (f32::MAX, f32::MIN);
        let mut previous = points[points.len() - 1];
        for &current in points {
            let ((x0, y0), (x1, y1)) = (previous, current);
            if (y0 <= y) != (y1 <= y) {
                let x = x0 + (y - y0) * (x1 - x0) / (y1 - y0);
                left = left.min(x);
                right = right.max(x);
            }
            previous = current;
        }
        let start = (ceilf(left - 0.5) as i32).max(0);
        let end = (ceilf(right - 0.5) as i32).min(WIDTH);
        if end > start {
            let span = Rectangle::new(Point::new(start, row), Size::new((end - start) as u32, 1));
            let _ = target.fill_solid(&span, color);
        }
    }
}

/// Draw a face of a convex object, if it faces the camera. `inside` is a
/// point inside the object.
fn draw_face<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    camera: &Camera,
    points: &[Vec3],
    inside: Vec3,
    color: Rgb888,
    distance: f32,
) {
    let mut normal = (points[1] - points[0])
        .cross(points[2] - points[0])
        .normalized();
    if normal.dot(points[0] - inside) < 0.0 {
        normal = -normal;
    }
    if normal.dot(points[0] - camera.position) < 0.0 {
        draw_polygon(target, camera, points, fog(shade(color, normal), distance));
    }
}

fn draw_sky<D: DrawTarget<Color = Rgb888>>(target: &mut D, camera: &Camera) {
    let _ = target.clear(SKY_TOP);
    // The bands are far away and very wide, and they lean with the camera.
    let (x, z) = (camera.position.x, camera.position.z + SKY_DISTANCE);
    let mut bottom = -300.0;
    for (top, color) in SKY {
        let band = [
            Vec3::new(x - 3000.0, bottom, z),
            Vec3::new(x + 3000.0, bottom, z),
            Vec3::new(x + 3000.0, top, z),
            Vec3::new(x - 3000.0, top, z),
        ];
        draw_polygon(target, camera, &band, color);
        bottom = top;
    }
    // The sun, setting: the ground hides its lower part.
    let center = Vec3::new(x, 38.0, z - 1.0);
    let sun: [Vec3; 20] = core::array::from_fn(|i| {
        let angle = i as f32 * (2.0 * core::f32::consts::PI / 20.0);
        center + Vec3::new(55.0 * cosf(angle), 55.0 * sinf(angle), 0.0)
    });
    draw_polygon(target, camera, &sun, SUN);
}

fn draw_ground<D: DrawTarget<Color = Rgb888>>(target: &mut D, camera: &Camera) {
    let eye = camera.position;
    let first_row = floorf(eye.z / TILE) as i32;
    let last_row = floorf((eye.z + GROUND_FAR) / TILE) as i32;
    for row in first_row..=last_row {
        let (z0, z1) = (row as f32 * TILE, (row + 1) as f32 * TILE);
        let distance = (z0 + z1) / 2.0 - eye.z;
        let quad = |x0: f32, x1: f32| {
            [
                Vec3::new(x0, 0.0, z0),
                Vec3::new(x1, 0.0, z0),
                Vec3::new(x1, 0.0, z1),
                Vec3::new(x0, 0.0, z1),
            ]
        };
        let contrast =
            ((CHECKER_FADE.1 - distance) / (CHECKER_FADE.1 - CHECKER_FADE.0)).clamp(0.0, 1.0);
        let shades = |[dark, light]: [Rgb888; 2]| {
            let average = mix(dark, light, 0.5);
            [dark, light].map(|color| fog(mix(average, color, contrast), distance))
        };
        let corridor = shades(CORRIDOR_TILES);
        let outside = shades(OUTSIDE_TILES);

        // As wide as the camera sees at the far end of the row, and a bit.
        let reach = (z1 - eye.z) * 0.9 + 2.0 * TILE;
        let (left, right) = (eye.x - reach, eye.x + reach);
        if contrast > 0.0 {
            for column in floorf(left / TILE) as i32..=floorf(right / TILE) as i32 {
                let x0 = column as f32 * TILE;
                let colors = if (-CORRIDOR..CORRIDOR).contains(&x0) {
                    corridor
                } else {
                    outside
                };
                let color = colors[((row + column) & 1) as usize];
                draw_polygon(target, camera, &quad(x0, x0 + TILE), color);
            }
        } else {
            // Far away, a row is three stripes.
            draw_polygon(
                target,
                camera,
                &quad(left.min(-CORRIDOR), -CORRIDOR),
                outside[0],
            );
            draw_polygon(target, camera, &quad(-CORRIDOR, CORRIDOR), corridor[0]);
            draw_polygon(
                target,
                camera,
                &quad(CORRIDOR, right.max(CORRIDOR)),
                outside[0],
            );
        }
        let edge = fog(CORRIDOR_EDGE, distance);
        for x in [-CORRIDOR, CORRIDOR] {
            draw_polygon(target, camera, &quad(x - 0.2, x + 0.2), edge);
        }
    }
}

/// Shadows straight down, of the ship and the floating blocks. They show how
/// high things are.
fn draw_shadows<D: DrawTarget<Color = Rgb888>>(target: &mut D, camera: &Camera, game: &Game) {
    const Y: f32 = 0.02;
    for block in game.blocks.iter().filter(|block| block.min.y > 0.0) {
        let (min, max) = (block.min, block.max);
        let footprint = [
            Vec3::new(min.x, Y, min.z),
            Vec3::new(max.x, Y, min.z),
            Vec3::new(max.x, Y, max.z),
            Vec3::new(min.x, Y, max.z),
        ];
        let color = fog(SHADOW, camera.depth(block.center()));
        draw_polygon(target, camera, &footprint, color);
    }
    if game.mode != Mode::Crashed {
        let points = game
            .ship_points()
            .map(|point| Vec3::new(point.x, Y, point.z));
        let color = fog(SHADOW, camera.depth(game.ship));
        for (corners, _) in SHIP_FACES {
            draw_polygon(target, camera, &corners.map(|index| points[index]), color);
        }
    }
}

/// Something to draw above the ground.
enum Thing<'a> {
    Block(&'a Block),
    Crystal(Vec3),
    Ship,
    Piece(&'a Piece),
}

/// Draw the blocks, crystals and the ship, from the farthest to the nearest.
fn draw_things<D: DrawTarget<Color = Rgb888>>(target: &mut D, camera: &Camera, game: &Game) {
    let mut things: Vec<(f32, Thing)> = Vec::new();
    for block in &game.blocks {
        things.push((camera.depth(block.center()), Thing::Block(block)));
    }
    for &crystal in &game.crystals {
        things.push((camera.depth(crystal), Thing::Crystal(crystal)));
    }
    if game.mode == Mode::Crashed {
        for piece in &game.pieces {
            things.push((camera.depth(piece.center), Thing::Piece(piece)));
        }
    } else {
        things.push((camera.depth(game.ship), Thing::Ship));
    }
    things.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));

    for (distance, thing) in things {
        match thing {
            Thing::Block(block) => draw_block(target, camera, block, distance),
            Thing::Crystal(center) => draw_crystal(target, camera, center, game.time, distance),
            Thing::Ship => draw_ship(target, camera, game, distance),
            Thing::Piece(piece) => draw_piece(target, camera, piece, distance),
        }
    }
}

fn draw_block<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    camera: &Camera,
    block: &Block,
    distance: f32,
) {
    let corner = |number: usize| {
        let pick = |bit: usize, min: f32, max: f32| if number & bit == 0 { min } else { max };
        Vec3::new(
            pick(1, block.min.x, block.max.x),
            pick(2, block.min.y, block.max.y),
            pick(4, block.min.z, block.max.z),
        )
    };
    let color = match block.kind {
        Kind::Pillar => PILLAR,
        Kind::Floater => FLOATER,
        Kind::Wall => WALL,
    };
    for face in BOX_FACES {
        draw_face(
            target,
            camera,
            &face.map(corner),
            block.center(),
            color,
            distance,
        );
    }
}

/// A crystal: an octahedron that turns and floats up and down.
fn draw_crystal<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    camera: &Camera,
    center: Vec3,
    time: f32,
    distance: f32,
) {
    // Each crystal in its own rhythm, from where it is.
    let center = center + Vec3::new(0.0, 0.25 * sinf(time * 3.0 + center.x), 0.0);
    let angle = time * 2.5 + center.x;
    let (sin, cos) = (0.7 * sinf(angle), 0.7 * cosf(angle));
    let ring = [
        Vec3::new(cos, 0.0, sin),
        Vec3::new(-sin, 0.0, cos),
        Vec3::new(-cos, 0.0, -sin),
        Vec3::new(sin, 0.0, -cos),
    ]
    .map(|point| center + point);
    let top = center + Vec3::new(0.0, 1.0, 0.0);
    let bottom = center - Vec3::new(0.0, 1.0, 0.0);
    for i in 0..4 {
        let (a, b) = (ring[i], ring[(i + 1) % 4]);
        draw_face(target, camera, &[a, b, top], center, CRYSTAL, distance);
        draw_face(target, camera, &[b, a, bottom], center, CRYSTAL, distance);
    }
}

fn draw_ship<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    camera: &Camera,
    game: &Game,
    distance: f32,
) {
    let points = game.ship_points();
    for (corners, part) in SHIP_FACES {
        let face = corners.map(|index| points[index]);
        draw_face(target, camera, &face, game.ship, part_color(part), distance);
    }
    // The flame is behind and below the deck, so it never covers the ship.
    let flicker = 0.5 + 0.5 * sinf(game.time * 31.0);
    draw_polygon(
        target,
        camera,
        &game.flame_points(),
        mix(FLAME[0], FLAME[1], flicker),
    );
}

/// A piece of the ship after a crash. It is flat, so both sides count.
fn draw_piece<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    camera: &Camera,
    piece: &Piece,
    distance: f32,
) {
    let points = piece.points();
    let mut normal = (points[1] - points[0])
        .cross(points[2] - points[0])
        .normalized();
    if normal.dot(points[0] - camera.position) > 0.0 {
        normal = -normal;
    }
    let color = fog(shade(part_color(piece.part), normal), distance);
    draw_polygon(target, camera, &points, color);
}

fn part_color(part: Part) -> Rgb888 {
    match part {
        Part::Hull => HULL,
        Part::Deck => DECK,
        Part::Belly => BELLY,
    }
}

fn draw_text<D: DrawTarget<Color = Rgb888>>(target: &mut D, game: &Game, fps: u32) {
    let white = Rgb888::WHITE;
    let light = Rgb888::new(255, 230, 240);
    // Blinks once per second.
    let blink = game.time % 1.0 < 0.65;
    match game.mode {
        Mode::Title => {
            text(
                target,
                "CRYSTAL FLIGHT",
                (160, 42),
                &FONT_10X20,
                white,
                Alignment::Center,
            );
            text(
                target,
                "Steer with the arrows. Fly past the blocks\nand collect the crystals.",
                (160, 64),
                &FONT_6X10,
                light,
                Alignment::Center,
            );
            if blink {
                let message = "Press an arrow to start";
                text(
                    target,
                    message,
                    (160, 222),
                    &FONT_9X15_BOLD,
                    white,
                    Alignment::Center,
                );
            }
        }
        Mode::Playing => {
            text(
                target,
                &format!("{}", game.score()),
                (8, 22),
                &FONT_10X20,
                white,
                Alignment::Left,
            );
            if game.crystals_taken > 0 {
                let crystals = format!("{} crystals", game.crystals_taken);
                text(
                    target,
                    &crystals,
                    (8, 36),
                    &FONT_6X10,
                    light,
                    Alignment::Left,
                );
            }
            if game.best > 0 {
                let best = format!("Best {}", game.best);
                text(
                    target,
                    &best,
                    (312, 16),
                    &FONT_6X10,
                    light,
                    Alignment::Right,
                );
            }
        }
        Mode::Crashed => {
            let red = Rgb888::new(255, 80, 70);
            text(
                target,
                "CRASH",
                (160, 58),
                &FONT_10X20,
                red,
                Alignment::Center,
            );
            let score = format!("Score {}", game.score());
            text(
                target,
                &score,
                (160, 82),
                &FONT_9X15_BOLD,
                white,
                Alignment::Center,
            );
            let best: String = if game.new_best {
                "New best!".into()
            } else {
                format!("Best {}", game.best)
            };
            text(
                target,
                &best,
                (160, 98),
                &FONT_6X10,
                light,
                Alignment::Center,
            );
            if game.mode_time > RESTART_DELAY && blink {
                let message = "Press an arrow to fly again";
                text(
                    target,
                    message,
                    (160, 222),
                    &FONT_9X15_BOLD,
                    white,
                    Alignment::Center,
                );
            }
        }
    }
    let fps = format!("{fps} fps");
    text(
        target,
        &fps,
        (316, 236),
        &FONT_6X10,
        light,
        Alignment::Right,
    );
}

/// Text with a dark shadow, readable on any background. `position` is where
/// the baseline starts, or its middle when centered.
fn text<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    text: &str,
    (x, y): (i32, i32),
    font: &MonoFont,
    color: Rgb888,
    alignment: Alignment,
) {
    let shadow = MonoTextStyle::new(font, Rgb888::new(20, 10, 30));
    let _ = Text::with_alignment(text, Point::new(x + 1, y + 1), shadow, alignment).draw(target);
    let style = MonoTextStyle::new(font, color);
    let _ = Text::with_alignment(text, Point::new(x, y), style, alignment).draw(target);
}

/// From `a` (t = 0) to `b` (t = 1).
fn mix(a: Rgb888, b: Rgb888, t: f32) -> Rgb888 {
    let t = t.clamp(0.0, 1.0);
    let channel = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t + 0.5) as u8;
    Rgb888::new(
        channel(a.r(), b.r()),
        channel(a.g(), b.g()),
        channel(a.b(), b.b()),
    )
}

/// The color of a face, lit by the sun.
fn shade(color: Rgb888, normal: Vec3) -> Rgb888 {
    let light = AMBIENT + (1.0 - AMBIENT) * normal.dot(LIGHT).max(0.0);
    mix(Rgb888::BLACK, color, light)
}

/// Fade into the horizon's color with the distance.
fn fog(color: Rgb888, distance: f32) -> Rgb888 {
    mix(color, HORIZON, (distance - FOG.0) / (FOG.1 - FOG.0))
}
