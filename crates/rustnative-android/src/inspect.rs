//! The Android backend's answers to the inspection protocol (`PLAN.md`
//! Milestone 44), and the in-application overlay.
//!
//! Inspection starts when the launch intent of a debuggable application
//! carries `dev.rustnative.inspect` (`rustnative run android --inspect` adds
//! it). Any application can start the launcher activity with that extra, so
//! one built for release ignores it (`RnIntents.inspect`, L6-F39), and one
//! built without debug assertions holds no inspector to start
//! ([`STARTS_WHEN_ASKED`]). Then the server listens on the device's loopback
//! on [`PORT`], the endpoint (with its token) is written to
//! `getFilesDir()/rustnative/inspect.json`, and `rustnative inspect --android`
//! forwards the port with `adb forward` and reads the endpoint with `run-as`
//! (a debuggable build).
//!
//! The realized objects are the renderer's registry — each with its Java
//! class and identity hash code, and its rectangle as Android placed it —
//! so the mapping between the declarative tree and the views is read, not
//! reconstructed. The overlay is an `RnCanvasView` laid over the window as
//! its root's last child, taking no input.

use std::collections::HashMap;

use rustnative_core::inspect::{
    InspectBackend, Lifetimes, RealizedObject, STARTS_WHEN_ASKED, node_name,
};
use rustnative_core::{NodeId, Platform as _, PlatformCapabilities, Rect, WindowId};

use crate::jni_host::{Arg, Class, JavaRef, Ret, call_static};
use crate::registry::{WindowRegistry, WindowRuntime};

/// The device-side port the inspection server listens on.
pub(crate) const PORT: u16 = 7920;

/// Every window's renderer, answering for any of them.
struct AndroidInspect<'a> {
    windows: &'a HashMap<WindowId, WindowRuntime>,
}

/// `view`'s bounds in `root`, in pixels.
fn bounds(view: &JavaRef, root: &JavaRef) -> Option<[i32; 4]> {
    let values = call_static(
        Class::Views,
        "boundsIn",
        "(Landroid/view/View;Landroid/view/View;)[I",
        &[Arg::Obj(view), Arg::Obj(root)],
    )
    .ok()
    .map(Ret::ints)?;
    <[i32; 4]>::try_from(values.as_slice()).ok()
}

impl AndroidInspect<'_> {
    /// Every realized node of `window` at its window rectangle (dp), as
    /// Android placed it.
    fn window_rects(&self, window: WindowId) -> HashMap<NodeId, Rect> {
        let Some(runtime) = self.windows.get(&window) else { return HashMap::new() };
        let (Some(renderer), Some(root)) = (&runtime.renderer, &runtime.root) else {
            return HashMap::new();
        };
        let density = runtime.density.max(0.1);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            reason = "pixels over the density, rounded"
        )]
        let dp = |pixels: i32| (pixels as f32 / density).round() as i32;
        renderer
            .registry
            .iter()
            .filter_map(|(id, object)| {
                let [x, y, width, height] = bounds(&object.view, root)?;
                Some((id, Rect::new(dp(x), dp(y), dp(width), dp(height))))
            })
            .collect()
    }
}

impl InspectBackend for AndroidInspect<'_> {
    fn name(&self) -> &'static str {
        "android-views"
    }

    fn realized(&self, window: WindowId) -> Vec<RealizedObject> {
        let Some(renderer) =
            self.windows.get(&window).and_then(|runtime| runtime.renderer.as_ref())
        else {
            return Vec::new();
        };
        let mut objects: Vec<RealizedObject> = renderer
            .registry
            .iter()
            .map(|(id, object)| {
                let description = call_static(
                    Class::Views,
                    "identify",
                    "(Landroid/view/View;)[Ljava/lang/String;",
                    &[Arg::Obj(&object.view)],
                )
                .map(Ret::strings)
                .unwrap_or_default();
                let frame = crate::rendering::controls::frame(&object.view);
                RealizedObject {
                    node: node_name(id),
                    key: id.local_key(),
                    host_type: description.first().cloned().unwrap_or_default(),
                    handle: description.get(1).cloned(),
                    rect: Some(frame),
                }
            })
            .collect();
        objects.sort_by(|a, b| a.node.cmp(&b.node));
        objects
    }

    fn rects(&self, window: WindowId) -> Option<HashMap<NodeId, Rect>> {
        self.windows.contains_key(&window).then(|| self.window_rects(window))
    }

    fn lifetimes(&self) -> Lifetimes {
        let (created, destroyed) = self
            .windows
            .values()
            .filter_map(|runtime| runtime.renderer.as_ref())
            .fold((0, 0), |(created, destroyed), renderer| {
                (created + renderer.registry.created, destroyed + renderer.registry.destroyed)
            });
        Lifetimes {
            created,
            destroyed,
            live: created.saturating_sub(destroyed),
            recent: Vec::new(),
        }
    }

    fn capabilities(&self) -> PlatformCapabilities {
        crate::AndroidPlatform::new().capabilities()
    }

    fn style_capabilities(&self) -> rustnative_style::StyleCapabilities {
        rustnative_style::ANDROID
    }

    fn unit_mapping(&self) -> Option<rustnative_style::UnitMapping> {
        Some(rustnative_style::ANDROID_UNITS)
    }

    fn mappers(&self) -> Vec<rustnative_core::inspect::MapperEntry> {
        crate::mappers::active_mappers()
            .into_iter()
            .map(|mapper| rustnative_core::inspect::MapperEntry {
                target: match mapper.target {
                    crate::MapperTarget::Kind(kind) => format!("every {kind:?}"),
                    crate::MapperTarget::Key(key) => format!("the node `{key}`"),
                },
                property: format!("{:?}", mapper.property),
                mode: format!("{:?}", mapper.mode).to_lowercase(),
            })
            .collect()
    }
}

/// Answers the inspector's pending requests for `window`; whether any
/// request was answered (the tree may have changed). Then brings the
/// overlay in line with the application's overlay mode. A request to quit
/// is `WindowRegistry::after_change`'s to carry out.
pub(crate) fn poll(registry: &mut WindowRegistry, window: WindowId) -> bool {
    let inspect = AndroidInspect { windows: &registry.windows };
    let answered = registry.with_application(|application| application.poll_inspection(&inspect));
    // Every node's window rectangle is a walk of the whole tree, so it is
    // taken only while an overlay is shown (L3-F30): with none, an empty
    // map answers whether one is.
    let list = registry.with_application(|application| {
        application.overlay_draw_list(window, &std::collections::HashMap::new())
    });
    let list = list.and_then(|_| {
        let rects = inspect.window_rects(window);
        registry.with_application(|application| application.overlay_draw_list(window, &rects))
    });
    if let Some(runtime) = registry.windows.get_mut(&window)
        && let Err(error) = sync_overlay(runtime, list.as_ref())
    {
        rustnative_core::log::error(&format!("the inspection overlay: {error}"));
    }
    answered
}

/// Shows, redraws, or removes the overlay.
fn sync_overlay(
    runtime: &mut WindowRuntime,
    list: Option<&rustnative_core::DrawList>,
) -> Result<(), crate::Error> {
    let Some(root) = runtime.root.clone() else { return Ok(()) };
    match (list, runtime.overlay.take()) {
        (None, None) => {}
        (None, Some(overlay)) => {
            call_static(
                Class::Views,
                "removeOverlay",
                "(Landroid/view/View;Landroid/view/View;)V",
                &[Arg::Obj(&root), Arg::Obj(&overlay)],
            )?;
        }
        (Some(list), existing) => {
            let bytes = crate::canvas::encode(list);
            let existing_arg = existing.as_ref().map_or(Arg::Null, Arg::Obj);
            runtime.overlay = call_static(
                Class::Views,
                "overlay",
                "(Landroid/view/View;Landroid/view/View;[B)Landroid/view/View;",
                &[Arg::Obj(&root), existing_arg, Arg::Bytes(&bytes)],
            )?
            .obj();
        }
    }
    Ok(())
}

/// Starts the inspection server when the launch intent asks for it, and
/// writes the endpoint where `rustnative inspect --android` reads it.
pub(crate) fn enable_from_intent(
    application: &mut rustnative_core::Application,
    intent: Option<&JavaRef>,
) {
    let Some(intent) = intent else { return };
    let asked =
        call_static(Class::Intents, "inspect", "(Landroid/content/Intent;)Z", &[Arg::Obj(intent)])
            .is_ok_and(Ret::bool);
    if !asked {
        return;
    }
    // Constant, so that a build that ignores the request leaves the
    // inspector out.
    if !STARTS_WHEN_ASKED {
        rustnative_core::log::error(
            "inspection was asked for, but this build has debug assertions off: turn \
             `debug-assertions` on in its profile, or enable `rustnative-core`'s \
             `inspect-in-release` feature",
        );
        return;
    }
    let bind = std::net::SocketAddr::from(([127, 0, 0, 1], PORT));
    match application.enable_inspection(Some(bind)) {
        Ok(endpoint) => {
            let written = crate::services::files_dir()
                .map(|files| files.join("rustnative"))
                .and_then(|directory| {
                    std::fs::create_dir_all(&directory)
                        .and_then(|()| {
                            std::fs::write(directory.join("inspect.json"), endpoint.to_file()?)
                        })
                        .map_err(rustnative_core::ServiceError::from_error)
                });
            match written {
                Ok(()) => crate::log::info(&format!(
                    "inspection listening on {} (rustnative inspect --android)",
                    endpoint.addr
                )),
                Err(error) => rustnative_core::log::error(&format!(
                    "inspection is listening, but its endpoint was not written: {error}"
                )),
            }
        }
        Err(error) => rustnative_core::log::error(&format!("inspection could not start: {error}")),
    }
}
