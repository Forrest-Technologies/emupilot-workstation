//! Fixed geometry keeps the toolbar independent of installed symbol fonts.
use super::*;
#[derive(Clone, Copy)]
pub(super) enum Icon {
    Plane,
    New,
    Folder,
    Import,
    Agent,
    Machines,
    Tabs,
    Settings,
    Home,
    Dot,
}
pub(super) fn paint(p: &Painter, center: Pos2, icon: Icon) {
    let at = |x, y| center + vec2(x, y);
    let rect = |x, y, w, h, c| {
        p.rect_filled(Rect::from_min_size(at(x, y), vec2(w, h)), 0, c);
    };
    let poly = |points: Vec<Pos2>, color| {
        p.add(Shape::convex_polygon(points, color, Stroke::NONE));
    };
    match icon {
        Icon::Plane => {
            poly(vec![at(-10., 3.), at(10., -9.), at(-3., 4.)], MINT);
            poly(vec![at(1., 4.), at(10., -9.), at(5., 10.)], MINT);
            poly(vec![at(-9., 9.), at(-5., 6.), at(-1., 6.), at(-4., 9.)], Color32::LIGHT_BLUE);
        }
        Icon::New => {
            rect(-10., -7., 17., 12., DIM);
            rect(-8., -5., 13., 8., PANEL);
            rect(-4., 5., 4., 3., DIM);
            rect(-6., 8., 8., 1., DIM);
            rect(1., 4., 10., 3., MINT);
            rect(5., 1., 3., 10., MINT);
        }
        Icon::Folder => {
            rect(-10., -7., 7., 4., Color32::from_rgb(199, 147, 52));
            rect(-10., -5., 18., 12., Color32::from_rgb(199, 147, 52));
            poly(vec![at(-10., 7.), at(-6., -2.), at(11., -2.), at(7., 7.)], Color32::from_rgb(246, 194, 82));
        }
        Icon::Import => {
            rect(-8., 6., 16., 3., DIM);
            rect(-8., 1., 3., 6., DIM);
            rect(5., 1., 3., 6., DIM);
            rect(-1.5, -9., 3., 8., MINT);
            poly(vec![at(-6., -2.), at(6., -2.), at(0., 4.)], MINT);
        }
        Icon::Agent => {
            let white = Color32::from_rgb(229, 239, 252);
            rect(-8., -5., 16., 12., white);
            rect(-1., -9., 2., 5., white);
            for x in [-3., 3.] {
                p.circle_filled(at(x, -1.), 1.5, PANEL);
            }
            rect(-4., 3., 8., 1., PANEL);
            rect(-11., -2., 2., 5., white);
            rect(9., -2., 2., 5., white);
        }
        Icon::Machines | Icon::Tabs => {
            rect(-9., -7., 18., 14., DIM);
            rect(-7., -5., 14., 10., PANEL);
            if matches!(icon, Icon::Machines) {
                rect(-7., -5., 4., 10., MINT);
            } else {
                for x in [-6., -1., 4.] {
                    rect(x, 1., 3., 3., MINT);
                }
            }
        }
        Icon::Settings => {
            for (x, y) in [(-4., -5.), (4., 0.), (-4., 5.)] {
                rect(-8., y, 16., 1., DIM);
                p.circle_filled(at(x, y), 2., MINT);
            }
        }
        Icon::Home => {
            poly(vec![at(-7., 0.), at(0., -6.), at(7., 0.)], MINT);
            rect(-5., 0., 10., 6., MINT);
            rect(-1., 2., 2., 4., BG);
        }
        Icon::Dot => {
            p.circle_filled(center, 3.5, MINT);
        }
    }
}
pub(super) fn button(ui: &mut Ui, icon: Icon, tip: &str, on: bool) -> bool {
    let (r, response) = ui.allocate_exact_size(Vec2::splat(28.), Sense::click());
    if on || response.hovered() {
        ui.painter().rect_filled(r, 3, ui.visuals().selection.bg_fill);
    }
    paint(ui.painter(), r.center(), icon);
    response.on_hover_text(tip).clicked()
}
