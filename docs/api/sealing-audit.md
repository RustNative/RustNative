# Sealing audit

Every public enum that is not `#[non_exhaustive]` and every public trait
without a `Sealed` supertrait, from the public-API snapshots in
`docs/api/crates/` (Task 1.12). Adding a variant to such an enum, or a
method to such a trait, breaks users; each item here has a decision:

- `exhaustive` — complete by design (a new case would be a breaking change
  anyway, as with `PointerPhase`);
- `open` — users implement it, so it stays unsealed;
- `pending` — not yet decided.

`tools/ratchets/sealing.py` fails on an unsealed item with no row here, and
on a row whose item is no longer unsealed. Change a decision by editing its
row; seal an item by marking it `#[non_exhaustive]` or adding the `Sealed`
supertrait, then remove its row (`--update`).

| Item | Kind | Decision | Why |
|---|---|---|---|
| `rustnative_android::Ownership` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_components::behaviour::DateSegment` | enum | exhaustive | closed: a date has a year, a month and a day |
| `rustnative_conformance::gaps::Kind` | enum | exhaustive | closed: the platform cannot, or the harness does not yet |
| `rustnative_conformance::host::ConformanceHost` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_conformance::host::Driver` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_conformance::host::Means` | enum | exhaustive | matched in full by our own crates: each backend's driver says what it does with each, and a fallback would hide that a new one is not done |
| `rustnative_conformance::host::Offer` | enum | exhaustive | matched in full by our own crates: each backend's driver says what it does with each, and a fallback would hide that a new one is not done |
| `rustnative_conformance::host_keys::Feed` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_conformance::services::ServiceHost` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_conformance::suites::read_only::Kind` | enum | exhaustive | matched in full by our own crates: each backend's driver says what it does with each, and a fallback would hide that a new one is not done |
| `rustnative_core::AccessibleValue` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::Axis` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::CheckedState` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::ClipboardAction` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::ClipboardService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::Clock` | trait | open | the seam to a clock or runtime: an application may bring its own, and tests do |
| `rustnative_core::ColorScheme` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::Component` | trait | open | an application's own code implements it |
| `rustnative_core::Composition` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::ControlState` | enum | exhaustive | matched in full by our own crates: each backend picks a style by it, and `ComponentStyle` has a field for each |
| `rustnative_core::Cursor` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::DrawCommand` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::DropEffect` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::EnvValue` | trait | open | a blanket impl covers every type it can be for, so nobody can write another |
| `rustnative_core::Executor` | trait | open | the seam to a clock or runtime: an application may bring its own, and tests do |
| `rustnative_core::ExecutorHandle` | trait | open | the seam to a clock or runtime: an application may bring its own, and tests do |
| `rustnative_core::FileDialogKind` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::FileDialogService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::FrameClock` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_core::GamepadInput` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::GamepadSource` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_core::GesturePhase` | enum | exhaustive | closed: a gesture begins, changes, and ends or is taken away |
| `rustnative_core::GesturePolicy` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::HostContent` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::HostPins` | enum | exhaustive | matched in full by our own crates: each client decides by it whether it trusts a host |
| `rustnative_core::HttpService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::IntrinsicMeasurer` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_core::ItemExtent` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_core::LiveRegion` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::MotionPreference` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::Node` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::NodeKind` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::PathSegment` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::PermissionService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::Platform` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_core::PointerButton` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::PointerKind` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::PointerPhase` | enum | exhaustive | closed: a contact goes down, moves, and goes up or is taken away |
| `rustnative_core::Preference` | trait | open | an application's own code implements it |
| `rustnative_core::PureComponent` | trait | open | an application's own code implements it |
| `rustnative_core::Repeat` | enum | exhaustive | closed: once, a number of times, or without end |
| `rustnative_core::Resumed` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::StateChange` | enum | exhaustive | matched in full by our own crates: a store must do each, and there is no right thing for one it does not know |
| `rustnative_core::StateStore` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::StorageService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::SystemService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::Track` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_core::TreeError` | enum | exhaustive | matched in full by our own crates: three backends turn each case into an error of their own |
| `rustnative_core::TreeOp` | enum | exhaustive | matched in full by our own crates: each backend applies it, and one left out leaves the screen stale |
| `rustnative_core::WheelDelta` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::Winner` | enum | exhaustive | closed: the framework, the host, or both |
| `rustnative_core::accessibility::AccessibleValue` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::accessibility::CheckedState` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::accessibility::LiveRegion` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::affinity::NotSend` | trait | open | a blanket impl covers every type it can be for, so nobody can write another |
| `rustnative_core::animation::FrameClock` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_core::animation::MotionPreference` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::animation::Repeat` | enum | exhaustive | closed: once, a number of times, or without end |
| `rustnative_core::api_schema::ApiSchema` | trait | open | an application's own code implements it |
| `rustnative_core::clock::Clock` | trait | open | the seam to a clock or runtime: an application may bring its own, and tests do |
| `rustnative_core::component::Component` | trait | open | an application's own code implements it |
| `rustnative_core::component::PureComponent` | trait | open | an application's own code implements it |
| `rustnative_core::component::pure::PureComponent` | trait | open | an application's own code implements it |
| `rustnative_core::environment::ColorScheme` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::environment::EnvValue` | trait | open | a blanket impl covers every type it can be for, so nobody can write another |
| `rustnative_core::environment::Preference` | trait | open | an application's own code implements it |
| `rustnative_core::graphics::DrawCommand` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::graphics::PathSegment` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::i18n::DateStyle` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::i18n::LocaleService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::industrial::PrintService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::industrial::SerialPort` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::industrial::SerialService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::input::ClipboardAction` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::input::Composition` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::input::Cursor` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::DropEffect` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::GamepadInput` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::input::GamepadSource` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_core::input::GesturePhase` | enum | exhaustive | closed: a gesture begins, changes, and ends or is taken away |
| `rustnative_core::input::GesturePolicy` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::PointerButton` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::PointerKind` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::PointerPhase` | enum | exhaustive | closed: a contact goes down, moves, and goes up or is taken away |
| `rustnative_core::input::WheelDelta` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::Winner` | enum | exhaustive | closed: the framework, the host, or both |
| `rustnative_core::inspect::InspectBackend` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_core::inspect::Reply` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::layout::IntrinsicMeasurer` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_core::layout::Track` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_core::node::Node` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::node::NodeKind` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::node::TreeError` | enum | exhaustive | matched in full by our own crates: three backends turn each case into an error of their own |
| `rustnative_core::package::CapabilityPackage` | trait | open | an application's own code implements it |
| `rustnative_core::permission::PermissionService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::persistence::StateChange` | enum | exhaustive | matched in full by our own crates: a store must do each, and there is no right thing for one it does not know |
| `rustnative_core::persistence::StateStore` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::platform::Platform` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_core::product::CommerceService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::product::PushService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::product::SecureStorage` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::reconcile::TreeOp` | enum | exhaustive | matched in full by our own crates: each backend applies it, and one left out leaves the screen stale |
| `rustnative_core::scheduler::Executor` | trait | open | the seam to a clock or runtime: an application may bring its own, and tests do |
| `rustnative_core::scheduler::ExecutorHandle` | trait | open | the seam to a clock or runtime: an application may bring its own, and tests do |
| `rustnative_core::scheduler::Resumed` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::server_fn::ServerComponentDef` | trait | open | an application's own code implements it |
| `rustnative_core::server_fn::ServerFn` | trait | open | an application's own code implements it |
| `rustnative_core::services::ClipboardService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::services::DocumentService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::services::FileDialogKind` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::services::FileDialogService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::services::HostPins` | enum | exhaustive | matched in full by our own crates: each client decides by it whether it trusts a host |
| `rustnative_core::services::HttpService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::services::ShareService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::services::StorageService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::services::SystemService` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::services::WorkScheduler` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_core::style::ControlState` | enum | exhaustive | matched in full by our own crates: each backend picks a style by it, and `ComponentStyle` has a field for each |
| `rustnative_core::virtualization::Axis` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::virtualization::ItemExtent` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_core::wire::WireGesturePolicy` | enum | exhaustive | a wire format, read and written in full; the wire tests list each case, and the compiler tells them of a new one |
| `rustnative_core::wire::WireKind` | enum | exhaustive | a wire format, read and written in full; the wire tests list each case, and the compiler tells them of a new one |
| `rustnative_core::wire::WireWant` | enum | exhaustive | a wire format, read and written in full; the wire tests list each case, and the compiler tells them of a new one |
| `rustnative_data::Conditions` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_data::ImageDecoder` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_data::Interceptor` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_data::MachineState` | trait | open | an application's own code implements it |
| `rustnative_data::OperationState` | enum | exhaustive | closed by contract: a component shows every state (`C29`), and the compiler tells it of a new one |
| `rustnative_data::Owner` | enum | exhaustive | who is signed in: a fallback for an unknown case would let somebody see what is another's |
| `rustnative_data::QueryState` | enum | exhaustive | closed by contract: a component shows every state (`C29`), and the compiler tells it of a new one |
| `rustnative_data::Row` | trait | open | an application's own code implements it |
| `rustnative_data::Submission` | enum | exhaustive | closed by contract: a component shows every state (`C29`), and the compiler tells it of a new one |
| `rustnative_data::document::Document` | trait | open | an application's own code implements it |
| `rustnative_data::forms::Submission` | enum | exhaustive | closed by contract: a component shows every state (`C29`), and the compiler tells it of a new one |
| `rustnative_data::http::Interceptor` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_data::image::ImageDecoder` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_data::list::ListChange` | enum | exhaustive | closed: a list is changed by taking out, putting in and moving; who applies the steps must do each |
| `rustnative_data::machine::MachineState` | trait | open | an application's own code implements it |
| `rustnative_data::mutation::Owner` | enum | exhaustive | who is signed in: a fallback for an unknown case would let somebody see what is another's |
| `rustnative_data::operation::OperationState` | enum | exhaustive | closed by contract: a component shows every state (`C29`), and the compiler tells it of a new one |
| `rustnative_data::query::QueryState` | enum | exhaustive | closed by contract: a component shows every state (`C29`), and the compiler tells it of a new one |
| `rustnative_data::table::Row` | trait | open | an application's own code implements it |
| `rustnative_data::work::Conditions` | trait | open | a service: each backend has its own, and an application gives another, in its tests above all |
| `rustnative_drawlist::RasterTarget` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_drawlist::raster::RasterTarget` | trait | open | the seam to a backend: a backend outside this repository implements it |
| `rustnative_durable::Actor` | trait | open | an application's own code implements it |
| `rustnative_durable::Backend` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_durable::EventHandler` | trait | open | an application's own code implements it |
| `rustnative_durable::Signalled` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_durable::Workflow` | trait | open | an application's own code implements it |
| `rustnative_durable::WorkflowEngine` | trait | open | the contract a hosted engine, or another target, would implement |
| `rustnative_durable::actor::Actor` | trait | open | an application's own code implements it |
| `rustnative_durable::actor::Backend` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_durable::edge::AlarmClock` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_durable::events::EventHandler` | trait | open | an application's own code implements it |
| `rustnative_durable::workflow::Signalled` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_durable::workflow::Workflow` | trait | open | an application's own code implements it |
| `rustnative_durable::workflow::WorkflowEngine` | trait | open | the contract a hosted engine, or another target, would implement |
| `rustnative_i18n::PluralCategory` | enum | exhaustive | closed by CLDR: its six categories |
| `rustnative_linux::Ownership` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_linux::desktop::portal::Response` | enum | exhaustive | closed by the portal's protocol: granted, denied, and everything else ended |
| `rustnative_markup::AttrValue` | enum | exhaustive | matched in full by our own crates: the command line walks the markup, and one left out would silently be skipped |
| `rustnative_markup::Child` | enum | exhaustive | matched in full by our own crates: the command line walks the markup, and one left out would silently be skipped |
| `rustnative_markup::ast::AttrValue` | enum | exhaustive | matched in full by our own crates: the command line walks the markup, and one left out would silently be skipped |
| `rustnative_markup::ast::Child` | enum | exhaustive | matched in full by our own crates: the command line walks the markup, and one left out would silently be skipped |
| `rustnative_markup::ast::ElseBranch` | enum | exhaustive | matched in full by our own crates: the command line walks the markup, and one left out would silently be skipped |
| `rustnative_observe::Exporter` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_observe::export::Exporter` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_server::FromRequest` | trait | open | an application's own code implements it |
| `rustnative_server::IntoResponse` | trait | open | an application's own code implements it |
| `rustnative_server::auth::Policy` | trait | open | an application's own code implements it |
| `rustnative_server::auth::passkey::ChallengeStore` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_server::auth::session::EndedSessions` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_server::deferred::DeferredStore` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_server::deferred::Outcome` | enum | exhaustive | matched in full by our own crates: a store must do each, and there is no right thing for one it does not know |
| `rustnative_server::deploy::DeploymentAdapter` | trait | open | the contract a hosted engine, or another target, would implement |
| `rustnative_server::jobs::Job` | trait | open | an application's own code implements it |
| `rustnative_server::request::FromRequest` | trait | open | an application's own code implements it |
| `rustnative_server::response::IntoResponse` | trait | open | an application's own code implements it |
| `rustnative_server::serverless::path::ActorPath` | enum | exhaustive | matched in full by our own crates: two hosts decide by it whether a request reaches an actor |
| `rustnative_style::Direction` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_style::Pointer` | enum | exhaustive | matched in full by our own crates: the resolver judges by it which declarations hold, and one left out would silently never hold |
| `rustnative_style::Scheme` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_style::SetKind` | enum | exhaustive | matched in full by our own crates: the resolver judges by it which declarations hold, and one left out would silently never hold |
| `rustnative_style::State` | enum | exhaustive | matched in full by our own crates: the resolver judges by it which declarations hold, and one left out would silently never hold |
| `rustnative_style::StyleSupport` | enum | exhaustive | matched in full by our own crates: the resolver judges by it which declarations hold, and one left out would silently never hold |
| `rustnative_style::StyleValue` | enum | exhaustive | matched in full by our own crates: the test that no value breaks out of its style sheet lists each, and the compiler tells it of a new one |
| `rustnative_style::ValueKind` | enum | exhaustive | matched in full by our own crates: the resolver judges by it which declarations hold, and one left out would silently never hold |
| `rustnative_style::capability::StyleSupport` | enum | exhaustive | matched in full by our own crates: the resolver judges by it which declarations hold, and one left out would silently never hold |
| `rustnative_style::family::FontFamily` | enum | exhaustive | closed by CSS: a generic name or a name |
| `rustnative_style::model::Direction` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_style::model::Pointer` | enum | exhaustive | matched in full by our own crates: the resolver judges by it which declarations hold, and one left out would silently never hold |
| `rustnative_style::model::Scheme` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_style::model::SetKind` | enum | exhaustive | matched in full by our own crates: the resolver judges by it which declarations hold, and one left out would silently never hold |
| `rustnative_style::model::State` | enum | exhaustive | matched in full by our own crates: the resolver judges by it which declarations hold, and one left out would silently never hold |
| `rustnative_style::model::StyleValue` | enum | exhaustive | matched in full by our own crates: the test that no value breaks out of its style sheet lists each, and the compiler tells it of a new one |
| `rustnative_style::model::ValueKind` | enum | exhaustive | matched in full by our own crates: the resolver judges by it which declarations hold, and one left out would silently never hold |
| `rustnative_style::web::SizeValue` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_sync::Channel` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_sync::Crdt` | trait | open | an application's own code implements it |
| `rustnative_sync::Operation` | enum | exhaustive | closed: reading or writing; a rule with a fallback arm would allow an operation it never judged |
| `rustnative_sync::Presence` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_sync::Record` | trait | open | an application's own code implements it |
| `rustnative_sync::SyncTransport` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_sync::bus::QoS` | enum | exhaustive | closed by MQTT: 0, 1 and 2 |
| `rustnative_sync::channel::Channel` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_sync::channel::Presence` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_sync::crdt::Crdt` | trait | open | an application's own code implements it |
| `rustnative_sync::device::Actuate` | trait | open | an application's own code implements it |
| `rustnative_sync::device::DeviceModel` | trait | open | an application's own code implements it |
| `rustnative_sync::device::Reported` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_sync::live::ClientFrame` | enum | exhaustive | a wire format, read and written in full; the wire tests list each case, and the compiler tells them of a new one |
| `rustnative_sync::live::LiveApp` | trait | open | an application's own code implements it |
| `rustnative_sync::live::LiveImages` | enum | exhaustive | has no case and never will: it stands for a type of the `server` feature |
| `rustnative_sync::live::ServerFrame` | enum | exhaustive | a wire format, read and written in full; the wire tests list each case, and the compiler tells them of a new one |
| `rustnative_sync::live::WireComposition` | enum | exhaustive | a wire format, read and written in full; the wire tests list each case, and the compiler tells them of a new one |
| `rustnative_sync::live::WireEvent` | enum | exhaustive | a wire format, read and written in full; the wire tests list each case, and the compiler tells them of a new one |
| `rustnative_sync::mqtt::Authority` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_sync::replica::Operation` | enum | exhaustive | closed: reading or writing; a rule with a fallback arm would allow an operation it never judged |
| `rustnative_sync::replica::Record` | trait | open | an application's own code implements it |
| `rustnative_sync::replica::SyncTransport` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_tui::color::TermColor` | enum | exhaustive | closed by what terminals can be told: none, 16, 256, or red, green and blue |
| `rustnative_tui::decode::KeyKind` | enum | exhaustive | closed by the keyboard protocol: press, repeat, release |
| `rustnative_tui::decode::MouseButton` | enum | exhaustive | closed: `Other` has the number of every button without a name |
| `rustnative_types::Alignment` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_types::LayoutDirection` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_types::Overflow` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_types::SizeMode` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_types::geometry::Alignment` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_types::geometry::LayoutDirection` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_types::geometry::Overflow` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_types::geometry::SizeMode` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_update::PayloadKind` | enum | exhaustive | matched in full by our own crates: the updater decides by it where a payload goes; a new kind is meant to break |
| `rustnative_web::ClientLogic` | trait | open | an application's own code implements it |
| `rustnative_web::client::ClientLogic` | trait | open | an application's own code implements it |
| `rustnative_web::client::Navigate` | trait | open | a link, store or transport an application may bring its own of |
| `rustnative_windows::Ownership` | enum | exhaustive | closed: one or the other, there is no third |
