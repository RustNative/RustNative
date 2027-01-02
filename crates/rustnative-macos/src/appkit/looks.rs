//! What a style says, read back from the system's views and from the pixels
//! they draw.

use objc2::rc::Retained;
use objc2_app_kit::{
    NSBezelStyle, NSBitmapImageRep, NSButton, NSColor, NSDeviceRGBColorSpace, NSFont,
    NSFontDescriptorSymbolicTraits, NSTextField, NSView,
};
use objc2_foundation::{NSPoint, NSRect};
use rustnative_core::{
    Application, Color, ColumnStyle, Component, EdgeInsets, Event, LayoutStyle, Node, Overflow,
    Scalar, Size, SizeMode, StyleProperty as P, StyleSupport, Typography, VisualStyle, Window,
    WindowId, classes, environment::keys,
};

use super::testing::{Harness, on_main};
use super::view::{RnView, whole};

/// A component that only shows what `T` is the function for.
struct Shows(fn() -> Node);

impl Component for Shows {
    type Props = fn() -> Node;
    type Message = ();
    fn new(view: Self::Props) -> Self {
        Self(view)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, view: Self::Props) {
        self.0 = view;
    }
    fn view(&self) -> Node {
        (self.0)()
    }
    fn update(&mut self, _event: Event) {}
}

/// Shows `view` in a window of 320 by 320 points and hands `test` its views.
fn shown(view: fn() -> Node, test: impl FnOnce(&Harness) + Send + 'static) {
    on_main(move |main| {
        let window = Window::new("Looks", Size::new(320, 320));
        let mut application = Application::new(Shows(view), window);
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, main) };
        test(&harness);
    });
}

/// A picture of a view with all that is in it.
struct Picture {
    image: Retained<NSBitmapImageRep>,
    scale: usize,
}

impl Picture {
    /// What `view` draws on a display that has `scale` pixels for a point.
    fn of(view: &NSView, scale: u8) -> Self {
        let size = view.bounds().size;
        let scaled =
            |length: f64| isize::try_from(whole(length * f64::from(scale))).expect("small");
        // SAFETY: no planes are given, so it makes its own, in a format it
        // knows.
        let image = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                <NSBitmapImageRep as objc2::AnyThread>::alloc(),
                std::ptr::null_mut(),
                scaled(size.width),
                scaled(size.height),
                8,
                4,
                true,
                false,
                NSDeviceRGBColorSpace,
                0,
                0,
            )
        }
        .expect("a picture");
        image.setSize(size);
        view.cacheDisplayInRect_toBitmapImageRep(view.bounds(), &image);
        Self { image, scale: usize::from(scale) }
    }

    /// Red, green, blue, and alpha at (`x`, `y`) points from the top left.
    fn at(&self, x: f64, y: f64) -> (u8, u8, u8, u8) {
        let pixel = |points: f64| {
            let scale = u32::try_from(self.scale).expect("small");
            isize::try_from(whole((points * f64::from(scale)).floor())).expect("small")
        };
        let color = self.image.colorAtX_y(pixel(x), pixel(y)).expect("a pixel of it");
        let part = |part: f64| u8::try_from(whole(part * 255.0)).expect("a part of one");
        (
            part(color.redComponent()),
            part(color.greenComponent()),
            part(color.blueComponent()),
            part(color.alphaComponent()),
        )
    }
}

fn near(seen: (u8, u8, u8, u8), wanted: (u8, u8, u8)) -> bool {
    let near = |seen: u8, wanted: u8| seen.abs_diff(wanted) <= 3;
    near(seen.0, wanted.0) && near(seen.1, wanted.1) && near(seen.2, wanted.2) && seen.3 > 250
}

const fn boxed(width: u32, height: u32) -> LayoutStyle {
    LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height))
}

fn painted() -> Node {
    Node::column(
        "root",
        [
            Node::column_with_layout("box", [], boxed(100, 60), ColumnStyle::new()).with_style(
                VisualStyle::new()
                    .background(Color::rgb(200, 30, 30))
                    .border(Color::rgb(0, 0, 255))
                    .border_radius(20),
            ),
            Node::label("faint", "Faint").with_opacity(0.5),
        ],
    )
}

#[test]
fn a_box_is_painted_as_its_style_says() {
    shown(painted, |harness| {
        for scale in [1, 2] {
            let picture = Picture::of(&harness.outer("box"), scale);
            assert!(near(picture.at(50.0, 30.0), (200, 30, 30)), "{:?}", picture.at(50.0, 30.0));
            assert!(near(picture.at(50.0, 0.0), (0, 0, 255)), "{:?}", picture.at(50.0, 0.0));
            assert!(near(picture.at(0.0, 30.0), (0, 0, 255)), "{:?}", picture.at(0.0, 30.0));
            let corner = picture.at(1.0, 1.0);
            assert!(corner.3 < 8, "a rounded corner is not painted: {corner:?}");
        }
        let faint = harness.outer("faint").alphaValue();
        assert!((faint - 0.5).abs() < 0.01, "{faint}");
    });
}

/// One node for each row of the style table that the box above does not show.
fn table() -> Node {
    let open = ColumnStyle::new().overflow(Overflow::Visible);
    Node::column(
        "root",
        [
            Node::label("title", "Title").with_class(classes!("w-auto")).with_style(
                VisualStyle::new().foreground(Color::rgb(10, 120, 200)).typography(Typography {
                    family: "monospace".to_owned(),
                    size: 22,
                    weight: 700,
                }),
            ),
            Node::column_with_layout("card", [], boxed(100, 40), ColumnStyle::new())
                .with_class(classes!("bg-white shadow-lg")),
            Node::column_with_layout("open", [], boxed(100, 40), open),
            Node::label("gone", "Gone").hidden(true),
        ],
    )
    .with_class(classes!("bg-white p-8 items-start"))
}

// Plan 6.2: every row the table answers, read back from AppKit. The match has
// no wildcard for a property that is known, so a new one fails until it is
// read here.
#[test]
fn every_row_of_the_style_table_is_read_back_from_appkit() {
    shown(table, |harness| {
        let title = harness.native::<NSTextField>("title");
        let font = title.font().expect("the title's font");
        let card = harness.outer("card").frame().size;
        for (property, support) in rustnative_style::MACOS.rows() {
            assert!(!matches!(support, StyleSupport::Unavailable(_)), "{property}: {support:?}");
            match property {
                P::Foreground => {
                    let color = title.textColor().expect("a colour");
                    assert!((color.greenComponent() - 120.0 / 255.0).abs() < 0.01, "{color:?}");
                }
                P::FontFamily => assert!(font.isFixedPitch(), "{font:?}"),
                P::FontSize => assert!((font.pointSize() - 22.0).abs() < 0.01, "{font:?}"),
                P::FontWeight => assert!(
                    font.fontDescriptor()
                        .symbolicTraits()
                        .contains(NSFontDescriptorSymbolicTraits::TraitBold),
                    "{font:?}"
                ),
                // Below the card, where only its shadow darkens the page.
                P::Shadow => {
                    let (root, card) = (harness.outer("root"), harness.outer("card"));
                    let below = card.convertPoint_toView(NSPoint::new(50.0, 46.0), Some(&root));
                    for scale in [1, 2] {
                        let seen = Picture::of(&root, scale).at(below.x, below.y);
                        // The page's white is the window's to paint.
                        assert!(
                            seen.0 < 8 && (5..100).contains(&seen.3),
                            "a shadow below the card: {seen:?}"
                        );
                    }
                }
                P::Overflow => {
                    assert!(!harness.outer("open").clipsToBounds());
                    assert!(harness.outer("card").clipsToBounds());
                }
                P::Display => assert!(harness.outer("gone").isHidden()),
                // `a_box_is_painted_as_its_style_says`.
                P::Background | P::BorderColor | P::BorderRadius | P::Opacity => {}
                // The layout engine's (its own suites), which this backend
                // realizes by placing each view where it says.
                P::PaddingTop
                | P::PaddingEnd
                | P::PaddingBottom
                | P::PaddingStart
                | P::MarginTop
                | P::MarginEnd
                | P::MarginBottom
                | P::MarginStart
                | P::Width
                | P::Height
                | P::MinWidth
                | P::MinHeight
                | P::MaxWidth
                | P::MaxHeight
                | P::Gap
                | P::AlignItems
                | P::AlignSelf => assert_eq!((card.width, card.height), (100.0, 40.0)),
                _ => panic!("{property} is new: say what shows it here"),
            }
        }
    });
}

/// Two controls nobody styled, and two that somebody did.
fn controls() -> Node {
    let padding = EdgeInsets { top: 4, end: 12, bottom: 6, start: 8 };
    Node::column(
        "root",
        [
            Node::button("plain", "Go on"),
            Node::label("said", "Badge").with_class(classes!("w-auto")),
            Node::button("styled", "Go on")
                .with_class(classes!("bg-green-500 hover:bg-red-500 disabled:bg-blue-500")),
            Node::label("padded", "Badge")
                .with_class(classes!("w-auto"))
                .with_style(VisualStyle::new().padding(padding)),
        ],
    )
    .with_class(classes!("items-start"))
}

#[test]
fn a_control_nobody_styled_is_as_the_system_makes_it() {
    shown(controls, |harness| {
        let button = harness.native::<NSButton>("plain");
        // SAFETY: nobody is told of a press.
        let own = unsafe {
            NSButton::buttonWithTitle_target_action(
                &objc2_foundation::NSString::from_str("Go on"),
                None,
                None,
                objc2::MainThreadMarker::from(&*button),
            )
        };
        assert!(button.isBordered());
        assert_eq!(button.bezelStyle(), NSBezelStyle::Push);
        let font = |font: Option<Retained<NSFont>>| {
            let font = font.expect("a font");
            (font.fontName(), font.pointSize().to_bits())
        };
        assert_eq!(font(button.font()), font(own.font()));
        assert!((button.frame().size.height - own.intrinsicContentSize().height).abs() < 0.01);
        // No box of the framework's around it, and no layer drawn on.
        assert_eq!(
            Retained::as_ptr(&harness.outer("plain")).addr(),
            Retained::as_ptr(&button).addr()
        );
        let label = harness.native::<NSTextField>("said");
        assert_eq!(label.textColor(), Some(NSColor::labelColor()));
        let usual = NSFont::systemFontOfSize(NSFont::systemFontSize());
        assert_eq!(font(label.font()), font(Some(usual)));
        assert!(!label.isBezeled() && !label.drawsBackground() && !label.isEditable());
    });
}

#[test]
fn padding_is_around_a_controls_text() {
    shown(controls, |harness| {
        let plain = harness.outer("said");
        let plain = plain.alignmentRectForFrame(plain.frame()).size;
        let outer = harness.outer("padded");
        let size = outer.frame().size;
        assert_eq!((size.width, size.height), (plain.width + 20.0, plain.height + 10.0));
        let label = harness.native::<NSTextField>("padded");
        let words: NSRect = label.alignmentRectForFrame(label.frame());
        assert_eq!((words.origin.x, words.origin.y), (8.0, 4.0));
    });
}

#[test]
fn a_box_looks_as_the_state_it_is_in() {
    shown(controls, |harness| {
        let button = harness.native::<NSButton>("styled");
        assert!(!button.isBordered(), "the system's bezel would hide the box");
        let outer = harness.outer("styled").downcast::<RnView>().expect("a box");
        let seen = || Picture::of(&outer, 1).at(4.0, 4.0);
        let green = seen();
        assert!(green.1 > green.0 && green.1 > green.2, "{green:?}");
        outer.set_disabled(true);
        let blue = seen();
        assert!(blue.2 > blue.0 && blue.2 > blue.1, "{blue:?}");
        outer.set_disabled(false);
        assert_eq!(seen(), green);
    });
}

#[test]
fn a_declared_font_grows_with_the_text_scale_and_the_layout_follows() {
    shown(table, |harness| {
        let size = || harness.native::<NSTextField>("title").font().expect("a font").pointSize();
        let (before, card) = (harness.outer("title").frame(), harness.outer("card").frame());
        harness.with_registry(|registry| {
            registry.with_application(|application| {
                application.set_environment(&keys::TEXT_SCALE, Scalar::new(1.5));
            });
            registry.render(WindowId::PRIMARY).expect("a render");
        });
        harness.pump();
        assert!((size() - 33.0).abs() < 0.01, "{}", size());
        let (after, moved) = (harness.outer("title").frame(), harness.outer("card").frame());
        let grown = after.size.height - before.size.height;
        assert!(grown > 8.0 && after.size.width > 1.4 * before.size.width, "{after:?}");
        // The page's padding is in `rem`, which is the text's: 32 points, then 48.
        assert!((moved.origin.x - card.origin.x - 16.0).abs() < 0.01, "{card:?} {moved:?}");
        assert!((moved.origin.y - card.origin.y - 16.0 - grown).abs() < 0.01, "{card:?} {moved:?}");
        assert_eq!((moved.size.width, moved.size.height), (100.0, 40.0));
    });
}

#[test]
fn layout_is_in_points_and_drawn_sharp_on_a_display_of_twice_the_scale() {
    shown(table, |harness| {
        let title = harness.outer("title");
        let frame = title.frame();
        // Twice the pixels in each direction, of the same words: what is
        // drawn at twice the scale has edges the smaller picture cannot have.
        let (one, two) = (Picture::of(&title, 1), Picture::of(&title, 2));
        assert_eq!(two.image.pixelsWide(), 2 * one.image.pixelsWide());
        let (mut sharper, mut y) = (0, 0.0);
        while y < frame.size.height {
            let mut x = 0.0;
            while x + 1.0 < frame.size.width {
                sharper += i32::from(two.at(x, y).3.abs_diff(two.at(x + 0.5, y).3) > 128);
                x += 1.0;
            }
            y += 1.0;
        }
        assert!(sharper > 20, "{sharper} sharp edges inside a point");
        assert_eq!(title.frame(), frame);
    });
}
