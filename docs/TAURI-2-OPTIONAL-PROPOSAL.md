# Optional Tauri 2 desktop application

## Shape

Keep EmuTrim's Rust control API as the single authority for discovery, ownership, reservations, lifecycle, ADB, profiles, and restore. Add a thin Tauri 2 shell that starts one in-process Rust command service and serves the existing web frontend as its UI. The web dashboard remains usable in a browser; Tauri is an optional packaging and presentation layer.

## Boundaries

- Reuse existing Rust domain modules and expose a small typed command/event façade to the frontend through Tauri commands and events.
- Keep all trust-boundary checks, reservation transitions, process identity checks, and mutation safety in Rust; the UI never edits reservation state directly.
- Use Tauri's application window, menu, and notifications only for desktop concerns. Do not duplicate lifecycle logic in JavaScript.
- Keep the current HTTP dashboard/API as the first integration seam so browser and desktop clients observe the same state model.

## Delivery

1. Extract/document the existing dashboard API as the stable frontend contract.
2. Add a minimal Tauri 2 shell that starts the existing control service and points the webview at the frontend.
3. Add typed event forwarding for fleet transitions and lifecycle errors; retain polling as a compatibility fallback.
4. Package per-platform only after native process ownership, SDK discovery, and release qualification are proven in the shell.

## Risks and non-goals

The shell must not own emulator processes or bypass the reservation namespace. Tauri introduces platform packaging, signing, and webview-version work, so it should remain optional until browser acceptance is complete. No Tauri dependency, repository restructuring, or implementation is proposed by this document.
