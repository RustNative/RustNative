# The rendering-surface hand-off

`PLAN.md` Milestone 40: a tree node that owns a host-native rendering surface,
laid out and clipped by the framework, with documented lifetime, resize, DPI,
and present semantics. It is the shape an application with its own rendering
core and a native UI shell needs. The node is `Node::native_surface` (builder)
or `<Surface key="…" />` (markup), added in Milestone 29; this document is its
contract. The Windows and Android backends implement it as written here; the
headless backend models it.

## Lifetime

- The surface exists from the render that inserts its node to the render that
  removes it. The framework creates its native object (on Windows, a child
  window of the class `RustNativeFrameworkSurface`) and destroys it.
- The application first learns of it from `Event::SurfaceResized`, which
  carries a `SurfaceId`; `rustnative_windows::native_surface(id)` turns that
  into a `SurfaceHandle` implementing `raw-window-handle`'s traits, the form
  `wgpu`, `ash-window`, and `glutin` accept.
- On Windows a `SurfaceHandle` keeps the window it names (it is `Clone`, not
  `Copy`): when its node is removed, or the window around it closes, the
  surface's window is hidden and taken out of the tree, and destroyed when the
  last handle is dropped. A render thread holding one never presents to a
  window that is gone, nor to another that was given its handle value. Drop
  the swapchain and the handle when the node goes away.
- On Android the system destroys a surface whenever its window is out of
  sight (every `onStop`) and makes a new one when it is back, while the node
  stays. The application hears of it as `Event::SurfaceResized` with a `size`
  of 0×0: stop presenting and drop the swapchain in that handler, and make
  them again from the next `SurfaceResized`, whose `SurfaceId` is the same.
  When Android takes the surface it is delivered before `surfaceDestroyed`
  returns; when a render hides the node, or something it is in, before the
  view is hidden. If the framework is at work when Android takes it, the
  event follows that work, and the handle alone is taken back before
  `surfaceDestroyed` returns. If the node is removed instead, its removal is
  the notice, and its handle is taken back before its view goes.
  `rustnative_android::SurfaceHandle` is `Clone`, not `Copy`, and holds the
  `ANativeWindow`: a render thread that is late presents to an abandoned
  queue and gets an error (`VK_ERROR_SURFACE_LOST_KHR`), never freed memory.
- The same node keeps the same surface across renders — resizes, moves, and a
  scheme or theme switch never recreate it.

## Resize

- `Event::SurfaceResized` is raised whenever the surface's laid-out size
  changes, including the first time it is laid out. `size` is in the backend's
  device pixels — what a swapchain is created with.
- The framework never paints the surface and never erases its background: every
  pixel is the application's. A resize invalidates nothing on its own; the
  application re-creates or resizes its swapchain on the event.

## DPI

- `scale_factor` is device pixels per layout unit — `GetDpiForWindow / 96` on
  Windows. An application renders its content at that scale.
- When the window's DPI changes (it moved to another monitor, or the display
  setting changed), Windows sends `WM_DPICHANGED` with a suggested window
  rectangle: the framework moves the window to that rectangle and raises
  `SurfaceResized` **for every surface**, even one whose size did not change,
  with the new `scale_factor` — held by
  `native::graphics_integration::a_dpi_change_moves_the_window_and_re_reports_every_surface`.
- Layout is in logical pixels: a surface laid out 200 units wide has a `size`
  400 pixels wide at 200 %.

## Present

- Presentation is the application's: the framework does not synchronize with
  the application's swapchain and never presents on its behalf. Painting
  (`WM_PAINT`) is validated without drawing, so the window manager never
  overwrites a frame.
- A surface inside a scroll container, or partly covered by a sibling, is
  clipped by the framework's layout (`WS_CLIPSIBLINGS | WS_CLIPCHILDREN`); the
  application renders its whole surface and the host shows the visible part.
- Rendering may happen on another thread: `SurfaceHandle` is `Send + Sync`. The
  events arrive on the UI thread.
