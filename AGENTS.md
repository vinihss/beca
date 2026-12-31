# Project-Specific Engineering Context: Beca Shell

## 1. Project Identity

The project is Beca, a desktop shell environment for Wayland, with Hyprland as a primary target environment.

The project is built in Rust and organized as a Cargo Workspace with multiple crates.

The system may include components such as:

- Desktop shell UI.
- Panels and bars.
- Wayland integration.
- Hyprland integration.
- Layer Shell surfaces.
- Background services and daemons.
- Process management.
- Application launching and management.
- Voice and audio interaction.
- CLI tooling.
- UI component catalogs and development tools.

This project is a desktop shell and system integration environment, not a conventional web application.

All architectural, implementation, testing, and dependency decisions must consider the constraints of a Wayland desktop environment, shell lifecycle, asynchronous system events, process management, desktop responsiveness, and native UI performance.

---

## 2. Existing Workspace Structure

The current workspace includes the following crates:

```text
crates/
├── beca-apps
├── beca-cli
├── beca-core
├── beca-daemon
├── beca-layer-shell
├── beca-panel
├── beca-process
├── beca-ui
├── beca-ui-catalog
└── beca-voice
```

Treat this structure as the existing architectural foundation.

Do not reorganize, rename, merge, split, or replace these crates without first understanding their current responsibilities and identifying a concrete architectural reason.

Before implementing a feature, inspect:

- The workspace root `Cargo.toml`.
- The affected crate's `Cargo.toml`.
- Its public API.
- Its internal modules.
- Its dependencies.
- Existing documentation.
- Existing tests.
- Related crates.
- Existing architectural conventions.

Do not infer crate responsibilities from their names alone.

---

## 3. Workspace Architecture

The project must remain modular and workspace-oriented.

Crates should represent meaningful system components, architectural boundaries, or technical responsibilities.

Maintain:

- Clear ownership of functionality.
- Explicit dependency direction.
- Small public APIs.
- Low coupling.
- High cohesion.
- Independently testable components.
- Controlled cross-crate communication.
- Minimal dependency exposure.

Do not turn `beca-core` into a dumping ground for unrelated functionality.

Do not create a generic `beca-common`, `beca-utils`, or `beca-shared` crate unless a clear architectural need exists.

Avoid excessive crate fragmentation.

A new crate must have a meaningful responsibility and provide an actual architectural benefit.

---

## 4. Crate Responsibility Guidelines

The following are initial architectural expectations. Validate them against the actual implementation before treating them as established contracts.

### beca-core

Potential responsibilities:

- Fundamental domain types.
- Core abstractions.
- Shared contracts.
- System state definitions.
- Common events and messages.
- Core configuration types.
- Shared functionality required by multiple components.

Rules:

- Keep it lightweight.
- Avoid infrastructure dependencies.
- Avoid UI-specific dependencies.
- Avoid importing higher-level application components.
- Do not use it as a dumping ground.
- Avoid putting feature-specific implementation here.
- Prefer stable contracts over implementation details.

`beca-core` should ideally remain one of the least volatile and least dependency-heavy crates.

### beca-ui

Potential responsibilities:

- UI primitives.
- Shared UI components.
- Visual abstractions.
- UI rendering and interaction utilities.
- Shared styling and design system elements.

Rules:

- Avoid coupling it to individual shell features.
- Avoid introducing system integration logic into UI components.
- Keep components reusable where reuse is meaningful.
- Avoid unnecessary dependencies.
- Maintain responsiveness.
- Avoid blocking UI execution.
- Separate rendering concerns from system operations.

### beca-panel

Potential responsibilities:

- Panel and bar functionality.
- Panel composition.
- Panel state.
- Widgets and panel-specific interactions.
- Panel behavior.

Rules:

- Keep panel-specific logic inside this crate.
- Use shared UI components where appropriate.
- Avoid duplicating UI primitives.
- Avoid embedding unrelated system services.
- Keep integration with Wayland and Hyprland behind appropriate abstractions.

### beca-layer-shell

Potential responsibilities:

- Wayland Layer Shell integration.
- Layer surface lifecycle.
- Surface configuration.
- Anchoring.
- Margins.
- Exclusive zones.
- Layer-specific protocols.
- Native Wayland integration.

Rules:

- Keep protocol-specific details isolated.
- Avoid exposing low-level Wayland details unnecessarily to other crates.
- Provide a clear API for higher-level components.
- Handle lifecycle and protocol events correctly.
- Consider surface destruction and cleanup.
- Avoid blocking event processing.
- Maintain compatibility with the project's supported compositor environments.
- Verify protocol support rather than assuming all compositors behave identically.

### beca-process

Potential responsibilities:

- Process spawning.
- Process supervision.
- Process lifecycle.
- Command execution.
- Process monitoring.
- Termination and cleanup.
- Process-related events.

Rules:

- Avoid blocking operations in async contexts.
- Handle process failures explicitly.
- Avoid orphaned processes.
- Handle cancellation and shutdown correctly.
- Avoid uncontrolled process spawning.
- Make process behavior observable.
- Keep command execution and UI interaction separated.
- Avoid shell injection risks.
- Prefer structured command arguments over dynamically constructed shell strings.

### beca-daemon

Potential responsibilities:

- Background services.
- Persistent runtime components.
- System coordination.
- Long-running tasks.
- Service lifecycle.
- Event processing.
- Background orchestration.

Rules:

- Keep daemon lifecycle explicit.
- Handle graceful shutdown.
- Avoid coupling the daemon to UI rendering.
- Avoid unnecessary global state.
- Use clear communication mechanisms.
- Handle service failures and restarts intentionally.
- Avoid unbounded queues.
- Avoid uncontrolled background tasks.
- Make long-running operations observable.

### beca-cli

Potential responsibilities:

- Command-line interface.
- Administrative commands.
- Shell control commands.
- Diagnostics.
- Development tooling.
- Interaction with runtime services.

Rules:

- Keep CLI parsing separate from business logic.
- Reuse application-level APIs or service contracts.
- Do not duplicate functionality from other crates.
- Avoid direct access to internal implementation details when a public API exists.
- Keep command output predictable.
- Provide useful error messages.

### beca-apps

Potential responsibilities:

- Application discovery.
- Application launching.
- Desktop entry handling.
- Application metadata.
- Application-related shell features.

Rules:

- Handle desktop application metadata safely.
- Validate external input.
- Avoid shell injection.
- Avoid unnecessary scanning.
- Consider caching.
- Handle filesystem changes when required.
- Keep app discovery and launching separate when responsibilities differ.

### beca-ui-catalog

Potential responsibilities:

- UI component catalog.
- Component previews.
- Development showcase.
- Visual testing.
- Component experimentation.
- UI examples.

Rules:

- Do not introduce production runtime dependencies into the shell just to support the catalog.
- Keep development-only dependencies isolated.
- Avoid coupling production components to the catalog.
- Reuse production UI components.
- Provide a convenient environment for testing visual components independently.

### beca-voice

Potential responsibilities:

- Audio capture.
- Voice interaction.
- Audio processing.
- Speech-related integrations.
- Voice input/output workflows.
- Voice-specific services.

Rules:

- Avoid blocking audio operations.
- Consider latency.
- Handle audio device failures.
- Handle cancellation.
- Avoid unnecessary copies of audio buffers.
- Consider streaming processing.
- Keep voice functionality isolated from unrelated UI and shell functionality.
- Avoid coupling the core shell to specific voice providers.
- Use interfaces or adapters for replaceable external services where appropriate.

---

## 5. Wayland and Hyprland Engineering

Treat Wayland and Hyprland integration as important technical boundaries.

Before implementing system integration:

1. Identify whether the functionality belongs to Wayland, Hyprland, a desktop protocol, or the shell itself.
2. Check the project's existing integration mechanisms.
3. Review supported protocol versions.
4. Review the existing event loop.
5. Review lifecycle and ownership.
6. Identify whether the operation is synchronous or asynchronous.
7. Avoid blocking UI or event processing.
8. Handle compositor-specific behavior explicitly where necessary.
9. Avoid assuming that all Wayland compositors expose identical behavior.
10. Isolate compositor-specific functionality.

Prefer a layered design:

```text
Shell Feature
      |
      v
Beca Abstraction
      |
      v
Wayland / Hyprland Adapter
      |
      v
Protocol / IPC / Native Integration
```

Do not allow low-level protocol details to spread throughout the entire workspace.

---

## 6. UI Responsiveness and Event-Driven Design

The shell must remain responsive.

Prioritize:

- Non-blocking UI.
- Event-driven architecture.
- Explicit state transitions.
- Efficient event processing.
- Minimal unnecessary rendering.
- Controlled background work.
- Cancellation.
- Graceful shutdown.
- Backpressure where necessary.
- Avoiding unbounded queues.
- Avoiding blocking I/O in UI or async event loops.

Do not introduce async everywhere.

Use async when required by the actual workload, such as:

- Network operations.
- Asynchronous IPC.
- Concurrent service operations.
- Event-driven I/O.
- Background workflows.

For CPU-intensive work, evaluate dedicated worker threads or appropriate task execution mechanisms instead of blocking an async runtime.

---

## 7. Cross-Crate Communication

Choose cross-crate communication based on the actual relationship between components.

Potential mechanisms include:

- Direct API calls.
- Traits.
- Events.
- Channels.
- IPC.
- Shared state with carefully controlled ownership.
- Async messaging.

Do not introduce a centralized event bus merely because the system has multiple crates.

Before introducing an event system, define:

- Event ownership.
- Event semantics.
- Event ordering requirements.
- Delivery guarantees.
- Cancellation behavior.
- Error handling.
- Backpressure.
- Lifecycle.
- Observability.

Prefer simple direct communication for simple relationships.

Use event-driven communication when components genuinely need decoupling or asynchronous coordination.

---

## 8. UI Architecture and Component Reuse

The UI architecture should support:

- Reusable components.
- Consistent visual behavior.
- Clear component boundaries.
- Independent component testing.
- Component previews.
- Responsive behavior.
- Low coupling with system integration.

Avoid:

- UI components directly spawning arbitrary processes.
- UI components directly managing system services.
- Components containing excessive business logic.
- Duplicated visual primitives.
- Generic abstractions that are more complicated than the components they abstract.
- Excessive shared mutable state.

When implementing a feature:

1. Determine whether reusable UI primitives already exist.
2. Reuse them where appropriate.
3. Avoid modifying unrelated UI components.
4. Keep feature-specific behavior within its responsible crate.
5. Add catalog examples when useful.
6. Test UI behavior independently from system integration where possible.

---

## 9. Development and Compilation Strategy

The project is expected to evolve through frequent development iterations.

Optimize for a fast feedback loop.

When changing a crate:

```bash
cargo fmt --check
cargo check -p <affected-crate>
cargo test -p <affected-crate> <test-filter>
```

When validating cross-crate integration:

```bash
cargo check --workspace
```

Before finalizing significant changes:

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
```

Do not run the entire workspace test suite after every small change unless the change requires it.

### Build time rules

- Avoid unnecessary dependencies.
- Avoid unnecessary features.
- Avoid unnecessary procedural macros.
- Avoid generic-heavy APIs without a reason.
- Keep dependency graphs narrow.
- Preserve incremental compilation.
- Avoid rebuilding unrelated components.
- Avoid frequent changes to foundational crates when a feature-specific crate is more appropriate.
- Measure compile time before attempting architectural changes.
- Consider caching.
- Consider `sccache`.
- Use Cargo timings to identify expensive crates.
- Keep development profiles optimized for iteration, not production performance.

Crate separation should be used primarily for architecture, ownership, dependency control, and maintainability. Do not assume more crates automatically produce faster builds.

---

## 10. Testing Strategy for Beca

Testing should be layered.

### Unit tests

Focus on:

- Domain logic.
- State transitions.
- Data transformations.
- Validation.
- Process command construction.
- Configuration parsing.
- Event logic.
- Pure functions.

Unit tests should be fast and deterministic.

### Crate tests

Test:

- Public crate APIs.
- Component behavior.
- Contract boundaries.
- Internal interactions.

### Integration tests

Test:

- Cross-crate behavior.
- Wayland integration where feasible.
- Hyprland IPC.
- Process lifecycle.
- Background service behavior.
- External integrations.

Use mocks or fakes only where they provide meaningful isolation.

### UI tests

Test:

- Component state.
- Input handling.
- State transitions.
- Rendering logic where supported.
- UI behavior independent from system integration.

### System tests

Use system-level tests only when needed.

Do not make the entire test suite dependent on a running Hyprland session.

Where possible, separate:

- Pure logic tests.
- Component tests.
- Integration tests.
- Environment-dependent tests.

Tests requiring Wayland or Hyprland should be explicitly identified and should not prevent routine development feedback.

---

## 11. Change Management

Before making architectural changes:

1. Understand the current implementation.
2. Identify the responsible crate.
3. Determine whether the change is local or cross-crate.
4. Review dependency implications.
5. Identify lifecycle implications.
6. Identify event and concurrency implications.
7. Identify UI implications.
8. Identify test implications.
9. Identify build-time implications.
10. Propose the smallest appropriate change.

Do not move functionality between crates merely to match an idealized architecture.

Prefer gradual architectural improvement over unnecessary rewrites.

---

## 12. Project-Specific Engineering Objective

The Beca project should evolve into a modular, extensible, maintainable, responsive, and reliable Wayland shell.

The architecture should support future features without creating unnecessary coupling.

Prioritize:

- Clean crate boundaries.
- Stable core abstractions.
- Isolation of system integration.
- Reusable UI components.
- Explicit lifecycle management.
- Event-driven behavior where justified.
- Efficient process management.
- Reliable background services.
- Fast development feedback.
- Low compilation overhead.
- Testable functionality.
- Pragmatic architectural evolution.

**Respect the existing workspace, understand each crate before modifying it, and evolve the architecture intentionally rather than imposing generic patterns.**

# Task Management & TODO Guidelines
- When viewing, querying, adding, updating, or deleting project tasks or TODOs, ALWAYS use the TODO MCP tools (`todo_get_tasks`, `todo_add_tasks`, `todo_update_tasks`, `todo_delete_tasks`, `todo_clear_category`, `todo_move_category`) on server `todo-mcp` or `todo-extension`.
- NEVER edit the `.todo` file directly with file modification tools.
