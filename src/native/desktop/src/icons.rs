use crate::draw::*;
use windows_sys::{Win32::Graphics::Gdi::*, core::w};

pub fn paint(c: &Canvas, b: Rect, key: &str, color: Color) {
    let size = b.2.min(b.3);
    if size < 1 {
        return;
    }
    if key == "Settings" {
        unsafe {
            let glyph = CreateFontW(
                -c.scale(((size * 72 + 99) / 100).max(9)),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                0,
                0,
                0,
                0,
                w!("Segoe MDL2 Assets"),
            );
            let old = SelectObject(c.dc, glyph);
            SetTextColor(c.dc, rgb(color));
            let mut r = b.scaled(c.dpi);
            let settings = 0xe713;
            DrawTextW(c.dc, &settings, 1, &mut r, CENTER | DT_NOPREFIX);
            SelectObject(c.dc, old);
            DeleteObject(glyph);
        }
        return;
    }
    let g = Shape::icon(c, b, color, 1.5);
    match key {
        "CheckCircle" => {
            g.disc([0., 0., 24., 24.], color);
            drop(g);
            Shape::icon(c, b, WHITE, 1.6).polyline(&[(6.5, 12.), (10., 15.5), (17.5, 8.)]);
        }
        "Info" => {
            g.ellipse(2., 2., 20., 20.);
            g.line(12., 10., 12., 17.);
            g.line(12., 6., 12., 6.5);
        }
        "Computer" => {
            g.rect(2., 3., 20., 14.);
            g.line(12., 17., 12., 21.);
            g.line(7., 21., 17., 21.)
        }
        "Phone" => {
            g.round([5., 1., 14., 22.], 2., None, true);
            g.line(11., 3., 13., 3.);
            g.ellipse(11.6, 20., 0.8, 0.8);
        }
        "More" => {
            for x in [2., 10., 18.] {
                g.disc([x, 10., 4., 4.], color);
            }
        }
        "Users" => {
            g.ellipse(4., 3., 9., 9.);
            g.arc([1., 12., 15., 15.], 180., 180.);
            g.line(1., 19.5, 16., 19.5);
            g.arc([12., 3., 9., 9.], 245., 205.);
            g.arc([10., 12., 13., 13.], 270., 90.);
        }
        "Globe" => {
            g.ellipse(2., 2., 20., 20.);
            g.ellipse(7., 2., 10., 20.);
            g.line(2., 12., 22., 12.);
        }
        "Moon" => {
            g.arc([2., 2., 20., 20.], 270., -270.);
            g.bezier([22., 12., 13., 17., 7., 10., 12., 2.]);
        }
        "AddPhone" => {
            g.line(16., 8., 16., 3.);
            g.arc([12., 1., 4., 4.], 0., -90.);
            g.line(14., 1., 4., 1.);
            g.arc([2., 1., 4., 4.], 270., -90.);
            g.line(2., 3., 2., 21.);
            g.arc([2., 19., 4., 4.], 180., -90.);
            g.line(4., 23., 14., 23.);
            g.arc([12., 19., 4., 4.], 90., -90.);
            g.line(8., 3., 10., 3.);
            g.ellipse(8.6, 20., 0.8, 0.8);
            g.line(14., 15., 22., 15.);
            g.line(18., 11., 18., 19.);
        }
        "Folder" => g.chain(&[(2, 6), (9, 6), (11, 9), (22, 9), (22, 21), (2, 21), (2, 6)]),
        "Processes" => {
            for y in [5., 12., 19.] {
                g.ellipse(2., y - 1., 2., 2.);
                g.line(8., y, 22., y);
            }
        }
        "Diagnostics" => g.chain(&[(1, 13), (6, 13), (9, 3), (14, 22), (18, 10), (23, 10)]),
        "Layers" => {
            g.chain(&[(2, 7), (12, 2), (22, 7), (12, 12), (2, 7)]);
            g.chain(&[(5, 10), (2, 12), (12, 17), (22, 12), (19, 10)]);
            g.chain(&[(5, 15), (2, 17), (12, 22), (22, 17), (19, 15)]);
        }
        "Wake" => {
            g.arc([3., 3., 18., 18.], 310., 280.);
            g.line(12., 1., 12., 11.);
        }
        "Close" => {
            g.line(4., 4., 20., 20.);
            g.line(20., 4., 4., 20.);
        }
        "Shield" => g.chain(&[
            (12, 2),
            (21, 6),
            (20, 16),
            (17, 20),
            (12, 23),
            (7, 20),
            (4, 16),
            (3, 6),
            (12, 2),
        ]),
        "Down" => g.chain(&[(5, 9), (12, 16), (19, 9)]),
        "Right" => g.chain(&[(9, 5), (16, 12), (9, 19)]),
        "Give" | "Take" => {
            g.line(3., 9., 21., 9.);
            g.chain(&[(16, 4), (21, 9), (16, 14)]);
            g.line(3., 17., 12., 17.);
            g.line(3., 17., 3., 21.);
        }
        "Refresh" => {
            g.arc([3., 3., 18., 18.], 45., 270.);
            g.line(18.364, 5.636, 21., 8.);
            g.line(21., 8., 15., 8.);
            g.line(21., 8., 21., 2.);
        }
        "Restart" => {
            g.arc([3., 3., 18., 18.], 190., 135.);
            g.arc([3., 3., 18., 18.], 10., 135.);
            g.chain(&[(21, 3), (21, 8), (16, 8)]);
            g.chain(&[(3, 21), (3, 16), (8, 16)]);
        }
        "Update" => {
            g.line(12., 3., 12., 17.);
            g.chain(&[(7, 8), (12, 3), (17, 8)]);
            g.line(3., 22., 21., 22.);
        }
        "Link" => {
            g.rotate(-42.);
            g.arc([1., 7., 13., 10.], 45., 270.);
            g.arc([10., 7., 13., 10.], 225., 270.);
            g.line(7., 12., 17., 12.);
        }
        "Download" => {
            g.chain(&[(2, 17), (2, 22), (22, 22), (22, 17)]);
            g.line(12., 2., 12., 16.);
            g.chain(&[(6, 10), (12, 16), (18, 10)]);
        }
        "Arrow" => {
            g.line(2., 12., 22., 12.);
            g.chain(&[(15, 5), (22, 12), (15, 19)]);
        }
        _ => {}
    }
}
