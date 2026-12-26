// Copyright 2026 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Move a branch of ornaments without replacing any of its surfaces.
//!
//! Run with `cargo run -p understory_examples --example layer_tree`.

use kurbo::{Point, Size};
use understory_layer_tree::layer::{LayerStore, SurfaceIds};
use understory_layer_tree::transform::Transform3d;

fn main() {
    let mut tree = LayerStore::new();
    let mut surfaces = SurfaceIds::new();
    let branch = tree.create_layer();
    let star = tree.create_layer();
    tree.set_bounds(star, Size::new(1.0, 1.0));
    tree.set_content(star, Some(surfaces.create()));
    tree.set_transform(star, Transform3d::from_translation(4.0, 0.0, 0.0));

    for (x, y) in [
        (4.0, 1.0),
        (3.0, 2.0),
        (5.0, 2.0),
        (2.0, 3.0),
        (4.0, 3.0),
        (6.0, 3.0),
    ] {
        let ornament = tree.create_layer();
        tree.add_child(branch, ornament);
        tree.set_bounds(ornament, Size::new(1.0, 1.0));
        tree.set_content(ornament, Some(surfaces.create()));
        tree.set_transform(ornament, Transform3d::from_translation(x, y, 0.0));
    }

    // Sample the frontmost layer at each cell center to draw a tiny preview.
    let mut changes = tree.evaluate();
    for offset in [0.0, 1.0] {
        if offset != 0.0 {
            tree.set_transform(branch, Transform3d::from_translation(offset, 0.0, 0.0));
            tree.evaluate_into(&mut changes);
            assert!(
                changes.content.is_empty(),
                "moving a branch preserves its content"
            );
            assert!(
                !changes.transforms.contains(&star.index()),
                "the star is outside the moving branch"
            );
            assert_eq!(
                changes.transforms.len(),
                7,
                "only the branch and its six children move"
            );
        }
        for row in 0..4 {
            for col in 0..9 {
                let point = Point::new(f64::from(col) + 0.5, f64::from(row) + 0.5);
                let cell = match tree.hit_test(point).first() {
                    Some(hit) if hit.layer == star => '*',
                    Some(_) => 'o',
                    None => ' ',
                };
                print!("{cell}");
            }
            println!();
        }
        println!(
            "{} transforms, {} content updates",
            changes.transforms.len(),
            changes.content.len()
        );
    }
}
