/**
 * DoTools L2 QuickJS Plugin SDK Type Definitions (API v1)
 *
 * Place `/// <reference path="./dotools.d.ts" />` at the top of your plugin script
 * or reference this file in `tsconfig.json` for full IDE autocompletion.
 *
 * Runtime Sandbox Guarantees (PRD §9.2):
 * - Executed inside isolated `dotools-plugin-worker` subprocess (QuickJS)
 * - Hard memory cap: 32 MiB; hard CPU/wall timeout: 3,000 ms
 * - Zero direct filesystem, network, shell, or OS APIs inside JS;
 *   return typed `ViewSpec` objects rendered natively by the Rust GPUI host.
 */

export type ViewState =
  | { state: "loading"; message?: string }
  | { state: "ready" }
  | { state: "empty"; title: string; subtitle?: string }
  | { state: "error"; code: string; message: string };

export interface SecondaryAction {
  id: string;
  label: string;
  shortcut_hint?: string;
  action: Record<string, unknown>;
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

export interface ListViewSpec {
  view: "list";
  title?: string;
  state: ViewState;
  items: Record<string, unknown>[];
}

export type ViewSpec = DetailViewSpec | FormViewSpec | ListViewSpec;

/**
 * Synchronous entrypoint invoked by `dotools-plugin-worker`.
 *
 * @param input User query text after the plugin trigger keyword.
 * @returns A typed `ViewSpec` rendered natively by DoTools GPUI.
 */
declare function main(input: string): ViewSpec;
