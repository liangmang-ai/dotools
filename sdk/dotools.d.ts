/**
 * DoTools L2 QuickJS Plugin SDK Type Definitions (API v1)
 *
 * Matches `crates/dotools-protocol/src/ui.rs` and `crates/dotools-protocol/src/plugin.rs` 1:1.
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

export type IfRunningPolicy = "focus" | "new_instance" | "skip";

export type ActionSpec =
  | { type: "open_url"; url: string }
  | { type: "open_path"; path: string }
  | { type: "launch_app"; app_id: string; args?: string[]; if_running?: IfRunningPolicy }
  | { type: "search_template"; url_template: string; encode_query?: boolean }
  | { type: "delay"; duration_ms: number }
  | { type: "wait_window"; app_or_title: string; timeout_ms: number }
  | { type: "notify"; title: string; body: string }
  | { type: "clipboard_set"; text: string }
  | { type: "prompt_handover"; message: string }
  | { type: "run_plugin"; plugin_id: string; input?: string }
  | { type: "invoke_target"; target_id: string; action: string };

export interface SecondaryAction {
  id: string;
  title: string;
  shortcut_hint?: string;
  action: ActionSpec;
  destructive?: boolean;
}

export type ItemTarget =
  | { target_kind: "application"; app_id: string; executable_path?: string }
  | { target_kind: "file"; path: string }
  | { target_kind: "directory"; path: string }
  | { target_kind: "url"; url: string }
  | { target_kind: "plugin"; plugin_id: string }
  | { target_kind: "clipboard_entry"; entry_id: string }
  | { target_kind: "reminder"; reminder_id: string }
  | { target_kind: "builtin"; command: string };

export interface SearchItem {
  id: string;
  kind: ItemKind;
  target: ItemTarget;
  title: string;
  subtitle?: string;
  source_hint?: string;
  icon?: string;
  badge?: string;
  pinned?: boolean;
  stale?: boolean;
  primary_action: ActionSpec;
  secondary_actions?: SecondaryAction[];
}

export interface Pagination {
  query_id: number;
  offset: number;
  limit: number;
  total: number;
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
