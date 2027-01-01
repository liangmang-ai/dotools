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

export interface ListViewItem {
  title: string;
  subtitle?: string;
  copy_text?: string;
}

export interface ListViewSpec {
  view: "list";
  title?: string;
  items: ListViewItem[];
}

export interface DetailViewSpec {
  view: "detail";
  title: string;
  body: string;
  copy_text?: string;
}

export interface FormFieldSpec {
  name: string;
  label: string;
  placeholder?: string;
  default_value?: string;
  required?: boolean;
}

export interface FormViewSpec {
  view: "form";
  title: string;
  submit_label?: string;
  fields: FormFieldSpec[];
}

export type ViewSpec = ListViewSpec | DetailViewSpec | FormViewSpec;

/**
 * Synchronous entrypoint invoked by `dotools-plugin-worker`.
 *
 * @param input User query text after the plugin trigger keyword.
 * @returns A typed `ViewSpec` rendered natively by DoTools GPUI.
 */
declare function main(input: string): ViewSpec;
