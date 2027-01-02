//! Painting a canvas' `DrawList` with Core Graphics, and its text with the
//! system's own text drawing in the system's font.

use objc2::AnyThread as _;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSImage, NSStringDrawing as _,
};
use objc2_core_foundation::{CFData, CFRetained, CGAffineTransform};
use objc2_core_graphics::{
    CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGContext, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGMutablePath, CGPath,
};
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString};
use rustnative_core::{
    DrawCommand, DrawList, ImageData, Paint, Path, PathSegment, RectF, Transform2D, Vec2,
};

use super::styling::{cg_color, ns_color, shadow_path};

fn rect(of: RectF) -> NSRect {
    NSRect::new(
        NSPoint::new(f64::from(of.x.get()), f64::from(of.y.get())),
        NSSize::new(f64::from(of.width.get()), f64::from(of.height.get())),
    )
}

fn point(of: Vec2) -> NSPoint {
    NSPoint::new(f64::from(of.x.get()), f64::from(of.y.get()))
}

fn fill_with(context: &CGContext, paint: Paint) {
    CGContext::set_fill_color_with_color(Some(context), Some(&cg_color(paint.color)));
}

fn stroke_with(context: &CGContext, paint: Paint) {
    CGContext::set_stroke_color_with_color(Some(context), Some(&cg_color(paint.color)));
    CGContext::set_line_width(Some(context), f64::from(paint.line_width().get()));
}

fn matrix(transform: Transform2D) -> CGAffineTransform {
    // `Transform2D::apply` is x' = m11·x + m21·y + dx, y' = m12·x + m22·y
    // + dy, as this one's (a, b, c, d, tx, ty) are for the same map.
    CGAffineTransform {
        a: f64::from(transform.m11.get()),
        b: f64::from(transform.m12.get()),
        c: f64::from(transform.m21.get()),
        d: f64::from(transform.m22.get()),
        tx: f64::from(transform.dx.get()),
        ty: f64::from(transform.dy.get()),
    }
}

fn native_path(path: &Path) -> CFRetained<CGMutablePath> {
    let native = CGMutablePath::new();
    let to = Some(&*native);
    let none = std::ptr::null();
    for segment in path.segments() {
        // SAFETY: a null transform is none, and a segment that needs a place
        // to start from gets one first.
        unsafe {
            if CGPath::is_empty(to.map(AsRef::as_ref))
                && !matches!(segment, PathSegment::MoveTo(_) | PathSegment::Close)
            {
                CGMutablePath::move_to_point(to, none, 0.0, 0.0);
            }
            match segment {
                PathSegment::MoveTo(at) => {
                    let at = point(*at);
                    CGMutablePath::move_to_point(to, none, at.x, at.y);
                }
                PathSegment::LineTo(at) => {
                    let at = point(*at);
                    CGMutablePath::add_line_to_point(to, none, at.x, at.y);
                }
                PathSegment::QuadTo { control, to: at } => {
                    let (c, at) = (point(*control), point(*at));
                    CGMutablePath::add_quad_curve_to_point(to, none, c.x, c.y, at.x, at.y);
                }
                PathSegment::CubicTo { first, second, to: at } => {
                    let (a, b, at) = (point(*first), point(*second), point(*at));
                    CGMutablePath::add_curve_to_point(to, none, a.x, a.y, b.x, b.y, at.x, at.y);
                }
                PathSegment::Close => {
                    if !CGPath::is_empty(to.map(AsRef::as_ref)) {
                        CGMutablePath::close_subpath(to);
                    }
                }
            }
        }
    }
    native
}

/// Paints `list` on `context`, whose y grows downwards.
pub(crate) fn paint(context: &CGContext, list: &DrawList) {
    let on = Some(context);
    // Each `Push*` opens a scope that its `Pop` closes. An opacity is that of
    // a layer, in which what overlaps does not show through.
    let mut scopes: Vec<bool> = Vec::new();
    for command in list.commands() {
        match command {
            DrawCommand::FillRect(of, paint) => {
                fill_with(context, *paint);
                CGContext::fill_rect(on, rect(*of));
            }
            DrawCommand::StrokeRect(of, paint) => {
                stroke_with(context, *paint);
                CGContext::stroke_rect(on, rect(*of));
            }
            DrawCommand::FillRoundedRect(of, radius, paint) => {
                fill_with(context, *paint);
                let path = shadow_path(rect(*of), f64::from(radius.get()), 0.0);
                CGContext::add_path(on, Some(&path));
                CGContext::fill_path(on);
            }
            DrawCommand::FillEllipse(of, paint) => {
                fill_with(context, *paint);
                CGContext::fill_ellipse_in_rect(on, rect(*of));
            }
            DrawCommand::StrokeLine(from, to, paint) => {
                stroke_with(context, *paint);
                let (from, to) = (point(*from), point(*to));
                CGContext::begin_path(on);
                CGContext::move_to_point(on, from.x, from.y);
                CGContext::add_line_to_point(on, to.x, to.y);
                CGContext::stroke_path(on);
            }
            DrawCommand::FillPath(path, paint) => {
                fill_with(context, *paint);
                CGContext::add_path(on, Some(&native_path(path)));
                CGContext::fill_path(on);
            }
            DrawCommand::StrokePath(path, paint) => {
                stroke_with(context, *paint);
                CGContext::add_path(on, Some(&native_path(path)));
                CGContext::stroke_path(on);
            }
            DrawCommand::Text { origin, text, size, color } => {
                let font = NSFont::systemFontOfSize(f64::from(size.get()).max(1.0));
                let color = ns_color(*color);
                // SAFETY: the keys are the framework's constants, and each
                // value is of the class that its key's documentation names.
                unsafe {
                    let attributes: Retained<NSDictionary<NSString, AnyObject>> =
                        NSDictionary::from_slices(
                            &[NSFontAttributeName, NSForegroundColorAttributeName],
                            &[font.as_ref(), color.as_ref()],
                        );
                    NSString::from_str(text)
                        .drawAtPoint_withAttributes(point(*origin), Some(&attributes));
                }
            }
            DrawCommand::Image(image, target) => {
                let Some(image) = cg_image(image) else { continue };
                let target = rect(*target);
                CGContext::save_g_state(on);
                // An image's first row is at its top, where y is largest.
                CGContext::translate_ctm(on, target.origin.x, target.origin.y + target.size.height);
                CGContext::scale_ctm(on, 1.0, -1.0);
                CGContext::draw_image(on, NSRect::new(NSPoint::ZERO, target.size), Some(&image));
                CGContext::restore_g_state(on);
            }
            DrawCommand::PushTransform(transform) => {
                CGContext::save_g_state(on);
                CGContext::concat_ctm(on, matrix(*transform));
                scopes.push(false);
            }
            DrawCommand::PushClip(of) => {
                CGContext::save_g_state(on);
                CGContext::clip_to_rect(on, rect(*of));
                scopes.push(false);
            }
            DrawCommand::PushOpacity(alpha) => {
                CGContext::save_g_state(on);
                CGContext::set_alpha(on, f64::from(alpha.get()));
                // SAFETY: there is no dictionary whose contents could be wrong.
                unsafe { CGContext::begin_transparency_layer(on, None) };
                scopes.push(true);
            }
            DrawCommand::Pop => {
                if let Some(layer) = scopes.pop() {
                    close(context, layer);
                }
            }
            // Nothing is seen of a region.
            DrawCommand::HitRegion(..) => {}
        }
    }
    for layer in scopes.into_iter().rev() {
        close(context, layer);
    }
}

fn close(context: &CGContext, layer: bool) {
    if layer {
        CGContext::end_transparency_layer(Some(context));
    }
    CGContext::restore_g_state(Some(context));
}

/// `image` as Core Graphics has one.
pub(crate) fn cg_image(image: &ImageData) -> Option<CFRetained<CGImage>> {
    let width = usize::try_from(image.width()).ok()?;
    let height = usize::try_from(image.height()).ok()?;
    let data = CFData::from_bytes(image.pixels());
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    // SAFETY: the name is the framework's constant.
    let space = unsafe { CGColorSpace::with_name(Some(objc2_core_graphics::kCGColorSpaceSRGB)) }?;
    let alpha = if image.is_premultiplied() {
        CGImageAlphaInfo::PremultipliedLast
    } else {
        CGImageAlphaInfo::Last
    };
    // SAFETY: the provider has `height` rows of `width` pixels of four bytes
    // each, which `ImageData` upholds, and a null decode array is none.
    unsafe {
        CGImage::new(
            width,
            height,
            8,
            32,
            width.checked_mul(4)?,
            Some(&space),
            CGBitmapInfo(alpha.0),
            Some(&provider),
            std::ptr::null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

/// `image` for a view, one point a pixel.
pub(crate) fn ns_image(image: &ImageData) -> Option<Retained<NSImage>> {
    let size = NSSize::new(f64::from(image.width()), f64::from(image.height()));
    let image = cg_image(image)?;
    Some(NSImage::initWithCGImage_size(NSImage::alloc(), &image, size))
}
