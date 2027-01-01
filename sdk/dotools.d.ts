/**
 * DoTools L2 QuickJS Plugin SDK Type Definitions (API v1)
 *
 * Matches `crates/dotools-protocol/src/ui.rs` and `plugin.rs` 1:1.
 * Runtime Sandbox Guarantees (PRD §9.2):
 * - Executed inside isolated `dotools-plugin-worker` subprocess (QuickJS)
 * - Hard memory cap: 32 MiB; hard CPU/wall timeout: 3,000 ms
 * - Zero direct filesystem, network, shell, or OS APIs inside JS;
 *   return typed `ViewSpec` objects rendered natively by the Rust GPUI host.
 */

export type ItemKind =
  | "application"
  | "file"
  | "directory"
  | "shortcut"
  | "workflow"
  | "plugin"
  | "clipboard"
  | "reminder"
  | "calculator"
  | "builtin_command";

export type ActionSpec =
  | { type: "open_url"; url: string; allow_retry?: boolean }
  | { type: "open_path"; path: string; allow_retry?: boolean }
  | { type: "launch_app"; app_id: string; args?: string[]; allow_retry?: boolean }
  | { type: "notify"; title: string; body: string; allow_retry?: boolean }
  | { type: "copy_text"; text: string; allow_retry?: boolean }
  | { type: "prompt_handover"; message: string };

export interface SecondaryAction {
  id: string;
  title: string;
  shortcut_hint?: string;
  destructive?: boolean;
  action: ActionSpec;
}

export interface SearchItem {
  id: string;
  kind: ItemKind;
  title: string;
  subtitle?: string;
  icon?: string;
  target: Record<string, unknown>;
  primary_action: ActionSpec;
  secondary_actions?: SecondaryAction[];
  source_hint?: string;
  badge?: string;
  pinned?: boolean;
  stale?: boolean;
}

export interface Pagination {
  page: number;
  page_size: number;
  has_more: boolean;
}

export type ViewState =
  | { state: "loading"; message?: string }
  | { state: "ready" }
  | { state: "empty"; title: string; subtitle?: string }
  | { state: "error"; code: string; message: string };

export interface ListViewSpec {
  view: "list";
  title?: string;
  state: ViewState;
  items: SearchItem[];
  pagination?: Pagination;
}

export interface DetailViewSpec {
  view: "detail";
  title: string;
  body: string;
  metadata?: [string, string][];
  actions?: SecondaryAction[];
}

export interface FormField {
  key: string;
  label: string;
  field_type: string;
  value: string;
  placeholder?: string;
  required?: boolean;
  options?: string[];
}

export interface FormValidationError {
  field_key: string;
  message: string;
}

export interface FormViewSpec {
  view: "form";
  title: string;
  submit_label: string;
  fields: FormField[];
  errors?: FormValidationError[];
}

export interface ActionsPanelViewSpec {
  view: "actions_panel";
  target_item_id: string;
  actions: SecondaryAction[];
}

export type ViewSpec =
  | ListViewSpec
  | DetailViewSpec
  | FormViewSpec
  | ActionsPanelViewSpec;

/**
 * Synchronous entrypoint invoked by `dotools-plugin-worker`.
 *
 * @param input User query text after the plugin trigger prefix/keyword.
 * @returns A typed `ViewSpec` rendered natively by DoTools GPUI.
 */
declare function main(input: string): ViewSpec;
