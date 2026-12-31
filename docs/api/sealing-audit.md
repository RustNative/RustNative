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
| `rustnative_android::MapperMode` | enum | pending |  |
| `rustnative_android::MapperTarget` | enum | pending |  |
| `rustnative_android::Ownership` | enum | pending |  |
| `rustnative_components::ButtonVariant` | enum | pending |  |
| `rustnative_components::ChartKind` | enum | pending |  |
| `rustnative_components::SectionLayout` | enum | pending |  |
| `rustnative_components::Tone` | enum | pending |  |
| `rustnative_components::behaviour::DateSegment` | enum | pending |  |
| `rustnative_components::behaviour::Outcome` | enum | pending |  |
| `rustnative_components::chart::ChartKind` | enum | pending |  |
| `rustnative_components::widgets::ButtonVariant` | enum | pending |  |
| `rustnative_components::widgets::SectionLayout` | enum | pending |  |
| `rustnative_components::widgets::Tone` | enum | pending |  |
| `rustnative_conformance::gaps::Kind` | enum | pending |  |
| `rustnative_conformance::host::ConformanceHost` | trait | pending |  |
| `rustnative_conformance::host::Driver` | trait | pending |  |
| `rustnative_conformance::host::Means` | enum | pending |  |
| `rustnative_conformance::host::Offer` | enum | pending |  |
| `rustnative_conformance::host_keys::Feed` | enum | pending |  |
| `rustnative_conformance::mutants::Action` | enum | pending |  |
| `rustnative_conformance::mutants::Mutation` | enum | pending |  |
| `rustnative_conformance::services::Outcome` | enum | pending |  |
| `rustnative_conformance::services::ServiceHost` | trait | pending |  |
| `rustnative_conformance::suites::read_only::Kind` | enum | pending |  |
| `rustnative_conformance::suites::read_only::Value` | enum | pending |  |
| `rustnative_core::AccessibleValue` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::Axis` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::CheckedState` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::ClipboardAction` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::ClipboardService` | trait | pending |  |
| `rustnative_core::Clock` | trait | pending |  |
| `rustnative_core::ColorScheme` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::Component` | trait | pending |  |
| `rustnative_core::Composition` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::ControlState` | enum | exhaustive | matched in full by our own crates: each backend picks a style by it, and `ComponentStyle` has a field for each |
| `rustnative_core::Cursor` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::DrawCommand` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::DropEffect` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::EnvValue` | trait | pending |  |
| `rustnative_core::Executor` | trait | pending |  |
| `rustnative_core::ExecutorHandle` | trait | pending |  |
| `rustnative_core::FileDialogKind` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::FileDialogService` | trait | pending |  |
| `rustnative_core::FrameClock` | trait | pending |  |
| `rustnative_core::GamepadInput` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::GamepadSource` | trait | pending |  |
| `rustnative_core::GesturePhase` | enum | exhaustive | closed: a gesture begins, changes, and ends or is taken away |
| `rustnative_core::GesturePolicy` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::HostContent` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::HostPins` | enum | exhaustive | matched in full by our own crates: each client decides by it whether it trusts a host |
| `rustnative_core::HttpService` | trait | pending |  |
| `rustnative_core::IntoChildren` | trait | pending |  |
| `rustnative_core::IntrinsicMeasurer` | trait | pending |  |
| `rustnative_core::ItemExtent` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_core::LiveRegion` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::LocalExecutor` | trait | pending |  |
| `rustnative_core::MotionPreference` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::Node` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::NodeKind` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::PathSegment` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::PermissionService` | trait | pending |  |
| `rustnative_core::Platform` | trait | pending |  |
| `rustnative_core::PointerButton` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::PointerKind` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::PointerPhase` | enum | exhaustive | closed: a contact goes down, moves, and goes up or is taken away |
| `rustnative_core::Preference` | trait | pending |  |
| `rustnative_core::PureComponent` | trait | pending |  |
| `rustnative_core::Repeat` | enum | exhaustive | closed: once, a number of times, or without end |
| `rustnative_core::Resumed` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::StateChange` | enum | exhaustive | matched in full by our own crates: a store must do each, and there is no right thing for one it does not know |
| `rustnative_core::StateStore` | trait | pending |  |
| `rustnative_core::StorageService` | trait | pending |  |
| `rustnative_core::SystemService` | trait | pending |  |
| `rustnative_core::Track` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_core::TreeError` | enum | exhaustive | matched in full by our own crates: three backends turn each case into an error of their own |
| `rustnative_core::TreeOp` | enum | exhaustive | matched in full by our own crates: each backend applies it, and one left out leaves the screen stale |
| `rustnative_core::WheelDelta` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::Winner` | enum | exhaustive | closed: the framework, the host, or both |
| `rustnative_core::accessibility::AccessibleValue` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::accessibility::CheckedState` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::accessibility::LiveRegion` | enum | exhaustive | matched in full by our own crates: each backend tells assistive technology by it, and one left out would silently not be told |
| `rustnative_core::affinity::NotSend` | trait | pending |  |
| `rustnative_core::animation::FrameClock` | trait | pending |  |
| `rustnative_core::animation::MotionPreference` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::animation::Repeat` | enum | exhaustive | closed: once, a number of times, or without end |
| `rustnative_core::api_schema::ApiSchema` | trait | pending |  |
| `rustnative_core::clock::Clock` | trait | pending |  |
| `rustnative_core::component::Component` | trait | pending |  |
| `rustnative_core::component::PureComponent` | trait | pending |  |
| `rustnative_core::component::pure::PureComponent` | trait | pending |  |
| `rustnative_core::environment::ColorScheme` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::environment::EnvValue` | trait | pending |  |
| `rustnative_core::environment::Preference` | trait | pending |  |
| `rustnative_core::graphics::DrawCommand` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::graphics::PathSegment` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::i18n::DateStyle` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::i18n::LocaleService` | trait | pending |  |
| `rustnative_core::industrial::PrintService` | trait | pending |  |
| `rustnative_core::industrial::SerialPort` | trait | pending |  |
| `rustnative_core::industrial::SerialService` | trait | pending |  |
| `rustnative_core::input::ClipboardAction` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::input::Composition` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::input::Cursor` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::DropEffect` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::GamepadInput` | enum | exhaustive | matched in full by our own crates: the page and the wire hand it on, and one left out would silently be lost |
| `rustnative_core::input::GamepadSource` | trait | pending |  |
| `rustnative_core::input::GesturePhase` | enum | exhaustive | closed: a gesture begins, changes, and ends or is taken away |
| `rustnative_core::input::GesturePolicy` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::PointerButton` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::PointerKind` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::PointerPhase` | enum | exhaustive | closed: a contact goes down, moves, and goes up or is taken away |
| `rustnative_core::input::WheelDelta` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::input::Winner` | enum | exhaustive | closed: the framework, the host, or both |
| `rustnative_core::inspect::InspectBackend` | trait | pending |  |
| `rustnative_core::inspect::Reply` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::layout::IntrinsicMeasurer` | trait | pending |  |
| `rustnative_core::layout::Track` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_core::node::IntoChildren` | trait | pending |  |
| `rustnative_core::node::Node` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::node::NodeKind` | enum | exhaustive | matched in full by our own crates: every backend, the page and the wire draw each; one left out would silently not be there |
| `rustnative_core::node::TreeError` | enum | exhaustive | matched in full by our own crates: three backends turn each case into an error of their own |
| `rustnative_core::package::CapabilityPackage` | trait | pending |  |
| `rustnative_core::permission::PermissionService` | trait | pending |  |
| `rustnative_core::persistence::StateChange` | enum | exhaustive | matched in full by our own crates: a store must do each, and there is no right thing for one it does not know |
| `rustnative_core::persistence::StateStore` | trait | pending |  |
| `rustnative_core::platform::Platform` | trait | pending |  |
| `rustnative_core::product::CommerceService` | trait | pending |  |
| `rustnative_core::product::PushService` | trait | pending |  |
| `rustnative_core::product::SecureStorage` | trait | pending |  |
| `rustnative_core::reconcile::TreeOp` | enum | exhaustive | matched in full by our own crates: each backend applies it, and one left out leaves the screen stale |
| `rustnative_core::scheduler::Executor` | trait | pending |  |
| `rustnative_core::scheduler::ExecutorHandle` | trait | pending |  |
| `rustnative_core::scheduler::LocalExecutor` | trait | pending |  |
| `rustnative_core::scheduler::Resumed` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::server_fn::ServerComponentDef` | trait | pending |  |
| `rustnative_core::server_fn::ServerFn` | trait | pending |  |
| `rustnative_core::services::ClipboardService` | trait | pending |  |
| `rustnative_core::services::DocumentService` | trait | pending |  |
| `rustnative_core::services::FileDialogKind` | enum | exhaustive | matched in full by our own crates: each backend maps it to its host's own, and one left out would silently be another |
| `rustnative_core::services::FileDialogService` | trait | pending |  |
| `rustnative_core::services::HostPins` | enum | exhaustive | matched in full by our own crates: each client decides by it whether it trusts a host |
| `rustnative_core::services::HttpService` | trait | pending |  |
| `rustnative_core::services::ShareService` | trait | pending |  |
| `rustnative_core::services::StorageService` | trait | pending |  |
| `rustnative_core::services::SystemService` | trait | pending |  |
| `rustnative_core::services::WorkScheduler` | trait | pending |  |
| `rustnative_core::style::ControlState` | enum | exhaustive | matched in full by our own crates: each backend picks a style by it, and `ComponentStyle` has a field for each |
| `rustnative_core::virtualization::Axis` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_core::virtualization::ItemExtent` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_core::wire::WireGesturePolicy` | enum | exhaustive | a wire format, read and written in full; the wire tests list each case, and the compiler tells them of a new one |
| `rustnative_core::wire::WireKind` | enum | exhaustive | a wire format, read and written in full; the wire tests list each case, and the compiler tells them of a new one |
| `rustnative_core::wire::WireWant` | enum | exhaustive | a wire format, read and written in full; the wire tests list each case, and the compiler tells them of a new one |
| `rustnative_data::Conditions` | trait | pending |  |
| `rustnative_data::ConflictPolicy` | enum | pending |  |
| `rustnative_data::FieldValue` | trait | pending |  |
| `rustnative_data::ImageDecoder` | trait | pending |  |
| `rustnative_data::Interceptor` | trait | pending |  |
| `rustnative_data::Kind` | enum | pending |  |
| `rustnative_data::MachineProblem` | enum | pending |  |
| `rustnative_data::MachineState` | trait | pending |  |
| `rustnative_data::MutationError` | enum | pending |  |
| `rustnative_data::NoValue` | enum | pending |  |
| `rustnative_data::OperationState` | enum | pending |  |
| `rustnative_data::Owner` | enum | pending |  |
| `rustnative_data::QueryState` | enum | pending |  |
| `rustnative_data::Row` | trait | pending |  |
| `rustnative_data::Rule` | enum | pending |  |
| `rustnative_data::Submission` | enum | pending |  |
| `rustnative_data::SubmitError` | enum | pending |  |
| `rustnative_data::document::Document` | trait | pending |  |
| `rustnative_data::document::ExternalChange` | enum | pending |  |
| `rustnative_data::forms::FieldValue` | trait | pending |  |
| `rustnative_data::forms::Kind` | enum | pending |  |
| `rustnative_data::forms::NoValue` | enum | pending |  |
| `rustnative_data::forms::Rule` | enum | pending |  |
| `rustnative_data::forms::Submission` | enum | pending |  |
| `rustnative_data::forms::SubmitError` | enum | pending |  |
| `rustnative_data::http::Interceptor` | trait | pending |  |
| `rustnative_data::image::ImageDecoder` | trait | pending |  |
| `rustnative_data::list::ListChange` | enum | pending |  |
| `rustnative_data::machine::MachineProblem` | enum | pending |  |
| `rustnative_data::machine::MachineState` | trait | pending |  |
| `rustnative_data::mutation::ConflictPolicy` | enum | pending |  |
| `rustnative_data::mutation::MutationError` | enum | pending |  |
| `rustnative_data::mutation::Owner` | enum | pending |  |
| `rustnative_data::operation::OperationState` | enum | pending |  |
| `rustnative_data::query::QueryState` | enum | pending |  |
| `rustnative_data::table::Row` | trait | pending |  |
| `rustnative_data::work::Conditions` | trait | pending |  |
| `rustnative_drawlist::RasterTarget` | trait | pending |  |
| `rustnative_drawlist::raster::RasterTarget` | trait | pending |  |
| `rustnative_durable::Actor` | trait | pending |  |
| `rustnative_durable::Backend` | trait | pending |  |
| `rustnative_durable::EventHandler` | trait | pending |  |
| `rustnative_durable::RemoteState` | enum | pending |  |
| `rustnative_durable::Signalled` | enum | pending |  |
| `rustnative_durable::Status` | enum | pending |  |
| `rustnative_durable::WorkerEvent` | enum | pending |  |
| `rustnative_durable::Workflow` | trait | pending |  |
| `rustnative_durable::WorkflowEngine` | trait | pending |  |
| `rustnative_durable::WorkflowError` | enum | pending |  |
| `rustnative_durable::actor::Actor` | trait | pending |  |
| `rustnative_durable::actor::Backend` | trait | pending |  |
| `rustnative_durable::edge::AlarmClock` | trait | pending |  |
| `rustnative_durable::events::EventHandler` | trait | pending |  |
| `rustnative_durable::operations::RemoteState` | enum | pending |  |
| `rustnative_durable::supervise::WorkerEvent` | enum | pending |  |
| `rustnative_durable::workflow::Signalled` | enum | pending |  |
| `rustnative_durable::workflow::Status` | enum | pending |  |
| `rustnative_durable::workflow::Workflow` | trait | pending |  |
| `rustnative_durable::workflow::WorkflowEngine` | trait | pending |  |
| `rustnative_durable::workflow::WorkflowError` | enum | pending |  |
| `rustnative_i18n::PluralCategory` | enum | exhaustive | closed by CLDR: its six categories |
| `rustnative_linux::DisplayServer` | enum | pending |  |
| `rustnative_linux::MapperMode` | enum | pending |  |
| `rustnative_linux::MapperTarget` | enum | pending |  |
| `rustnative_linux::Ownership` | enum | pending |  |
| `rustnative_linux::desktop::DisplayServer` | enum | pending |  |
| `rustnative_linux::desktop::notifications::Delivered` | enum | pending |  |
| `rustnative_linux::desktop::open_uri::Opened` | enum | pending |  |
| `rustnative_linux::desktop::portal::Response` | enum | pending |  |
| `rustnative_linux::desktop::single_instance::Claim` | enum | pending |  |
| `rustnative_markup::AttrValue` | enum | exhaustive | matched in full by our own crates: the command line walks the markup, and one left out would silently be skipped |
| `rustnative_markup::Child` | enum | exhaustive | matched in full by our own crates: the command line walks the markup, and one left out would silently be skipped |
| `rustnative_markup::ast::AttrValue` | enum | exhaustive | matched in full by our own crates: the command line walks the markup, and one left out would silently be skipped |
| `rustnative_markup::ast::Child` | enum | exhaustive | matched in full by our own crates: the command line walks the markup, and one left out would silently be skipped |
| `rustnative_markup::ast::ElseBranch` | enum | exhaustive | matched in full by our own crates: the command line walks the markup, and one left out would silently be skipped |
| `rustnative_observe::Exporter` | trait | pending |  |
| `rustnative_observe::Level` | enum | pending |  |
| `rustnative_observe::SpanKind` | enum | pending |  |
| `rustnative_observe::export::Exporter` | trait | pending |  |
| `rustnative_observe::trace::Level` | enum | pending |  |
| `rustnative_observe::trace::SpanKind` | enum | pending |  |
| `rustnative_server::Body` | enum | pending |  |
| `rustnative_server::FromRequest` | trait | pending |  |
| `rustnative_server::Handler` | trait | pending |  |
| `rustnative_server::IntoResponse` | trait | pending |  |
| `rustnative_server::auth::Policy` | trait | pending |  |
| `rustnative_server::auth::passkey::ChallengeStore` | trait | pending |  |
| `rustnative_server::auth::session::EndedSessions` | trait | pending |  |
| `rustnative_server::body::Body` | enum | pending |  |
| `rustnative_server::db::DbError` | enum | pending |  |
| `rustnative_server::deferred::Claim` | enum | pending |  |
| `rustnative_server::deferred::DeferredStore` | trait | pending |  |
| `rustnative_server::deferred::Outcome` | enum | pending |  |
| `rustnative_server::deploy::DeploymentAdapter` | trait | pending |  |
| `rustnative_server::deploy::Target` | enum | pending |  |
| `rustnative_server::handler::Handler` | trait | pending |  |
| `rustnative_server::jobs::Job` | trait | pending |  |
| `rustnative_server::jobs::ScheduleError` | enum | pending |  |
| `rustnative_server::request::FromRequest` | trait | pending |  |
| `rustnative_server::response::IntoResponse` | trait | pending |  |
| `rustnative_server::serverless::path::ActorPath` | enum | pending |  |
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
| `rustnative_sync::Access` | enum | pending |  |
| `rustnative_sync::Channel` | trait | pending |  |
| `rustnative_sync::ConflictPolicy` | enum | pending |  |
| `rustnative_sync::Crdt` | trait | pending |  |
| `rustnative_sync::Operation` | enum | pending |  |
| `rustnative_sync::Presence` | trait | pending |  |
| `rustnative_sync::PullReply` | enum | pending |  |
| `rustnative_sync::Record` | trait | pending |  |
| `rustnative_sync::SyncError` | enum | pending |  |
| `rustnative_sync::SyncTransport` | trait | pending |  |
| `rustnative_sync::Wrote` | enum | pending |  |
| `rustnative_sync::bus::QoS` | enum | pending |  |
| `rustnative_sync::bus::Refused` | enum | pending |  |
| `rustnative_sync::channel::Channel` | trait | pending |  |
| `rustnative_sync::channel::Presence` | trait | pending |  |
| `rustnative_sync::crdt::Crdt` | trait | pending |  |
| `rustnative_sync::device::Actuate` | trait | pending |  |
| `rustnative_sync::device::DeviceModel` | trait | pending |  |
| `rustnative_sync::device::DevicePolicy` | enum | pending |  |
| `rustnative_sync::device::Reported` | enum | pending |  |
| `rustnative_sync::live::ClientFrame` | enum | pending |  |
| `rustnative_sync::live::LiveApp` | trait | pending |  |
| `rustnative_sync::live::LiveImages` | enum | pending |  |
| `rustnative_sync::live::RenderMode` | enum | pending |  |
| `rustnative_sync::live::ServerFrame` | enum | pending |  |
| `rustnative_sync::live::WireComposition` | enum | pending |  |
| `rustnative_sync::live::WireEvent` | enum | pending |  |
| `rustnative_sync::mqtt::Authority` | trait | pending |  |
| `rustnative_sync::mqtt::Packet` | enum | pending |  |
| `rustnative_sync::replica::Access` | enum | pending |  |
| `rustnative_sync::replica::ConflictPolicy` | enum | pending |  |
| `rustnative_sync::replica::Operation` | enum | pending |  |
| `rustnative_sync::replica::PullReply` | enum | pending |  |
| `rustnative_sync::replica::Record` | trait | pending |  |
| `rustnative_sync::replica::SyncError` | enum | pending |  |
| `rustnative_sync::replica::SyncTransport` | trait | pending |  |
| `rustnative_sync::replica::Wrote` | enum | pending |  |
| `rustnative_tui::ColorDepth` | enum | pending |  |
| `rustnative_tui::color::ColorDepth` | enum | pending |  |
| `rustnative_tui::color::TermColor` | enum | pending |  |
| `rustnative_tui::decode::InputEvent` | enum | pending |  |
| `rustnative_tui::decode::KeyKind` | enum | pending |  |
| `rustnative_tui::decode::MouseButton` | enum | pending |  |
| `rustnative_tui::decode::MouseKind` | enum | pending |  |
| `rustnative_tui::decode::Reply` | enum | pending |  |
| `rustnative_tui::probe::ClipboardSupport` | enum | pending |  |
| `rustnative_tui::probe::NotificationProtocol` | enum | pending |  |
| `rustnative_tui::services::UrlOpener` | enum | pending |  |
| `rustnative_tui::term::Pushed` | enum | pending |  |
| `rustnative_tui::term::Signal` | enum | pending |  |
| `rustnative_tui::term::Terminal` | trait | pending |  |
| `rustnative_types::Alignment` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_types::LayoutDirection` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_types::Overflow` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_types::SizeMode` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_types::geometry::Alignment` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_types::geometry::LayoutDirection` | enum | exhaustive | closed: one or the other, there is no third |
| `rustnative_types::geometry::Overflow` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_types::geometry::SizeMode` | enum | exhaustive | matched in full by our own crates: the layout and each backend's own give space by it; one left out would silently be placed wrong |
| `rustnative_update::Decision` | enum | pending |  |
| `rustnative_update::PayloadKind` | enum | pending |  |
| `rustnative_update::UpdateError` | enum | pending |  |
| `rustnative_web::ClientLogic` | trait | pending |  |
| `rustnative_web::Strategy` | enum | pending |  |
| `rustnative_web::capability::PermissionState` | enum | pending |  |
| `rustnative_web::capability::SocketEvent` | enum | pending |  |
| `rustnative_web::client::ClientLogic` | trait | pending |  |
| `rustnative_web::client::ClientMessage` | enum | pending |  |
| `rustnative_web::client::IslandKind` | enum | pending |  |
| `rustnative_web::client::Navigate` | trait | pending |  |
| `rustnative_web::client::Note` | enum | pending |  |
| `rustnative_web::client::StateError` | enum | pending |  |
| `rustnative_web::client::rt::AbsDiff` | trait | pending |  |
| `rustnative_web::client::rt::Cast` | trait | pending |  |
| `rustnative_web::client::rt::Int` | trait | pending |  |
| `rustnative_web::client::rt::Operand` | trait | pending |  |
| `rustnative_web::client::rt::Value` | trait | pending |  |
| `rustnative_web::css::Container` | enum | pending |  |
| `rustnative_web::css::Display` | enum | pending |  |
| `rustnative_web::css::Flow` | enum | pending |  |
| `rustnative_web::css::Layer` | enum | pending |  |
| `rustnative_web::dom::Child` | enum | pending |  |
| `rustnative_web::mappers::MapperMode` | enum | pending |  |
| `rustnative_web::mappers::MapperTarget` | enum | pending |  |
| `rustnative_web::page::Strategy` | enum | pending |  |
| `rustnative_web_testing::Error` | enum | pending |  |
| `rustnative_windows::MapperMode` | enum | pending |  |
| `rustnative_windows::MapperTarget` | enum | pending |  |
| `rustnative_windows::Ownership` | enum | pending |  |
| `rustnative_windows::update::Launch` | enum | pending |  |
