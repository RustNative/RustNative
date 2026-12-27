// What the runtime reads that TypeScript's own `dom` library does not know,
// each only after asking whether it is there. For the type check
// (`jsconfig.json`); never shipped.

declare function showSaveFilePicker(options: { suggestedName: string }): Promise<{
  createWritable(): Promise<{ write(text: string): Promise<void>; close(): Promise<void> }>;
}>;

interface Navigator {
  readonly bluetooth?: any;
  readonly connection?: { readonly saveData?: boolean };
}

interface Document {
  readonly permissionsPolicy?: { allowsFeature(feature: string): boolean };
  readonly featurePolicy?: { allowsFeature(feature: string): boolean };
}

// Node's, where the tests run the runtime.
interface MessagePort {
  unref?(): void;
}

interface PerformanceEntry {
  readonly type?: string;
}
