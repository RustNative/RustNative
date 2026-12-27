// What the server writes into the service worker (`pwa.rs`), and what
// TypeScript's own `webworker` library does not know. For the type check
// (`jsconfig.sw.json`); never shipped.

declare const __RN_PRECACHE__: string[];
declare const __RN_KEEP__: string[];
declare const __RN_LIFETIME__: number;

interface ServiceWorkerRegistration {
  // Background Sync, where the browser has it.
  readonly sync?: any;
}
