# PRD 附录 A 验收记录

每个编号对应 [PRD 附录 A](PRD.md#附录-a核心验收矩阵release-gate) 的一条验收用例。第二列列出可用 `cargo test --workspace --locked 测试函数名` 运行的回归测试。第三列记录仍需补测、实现或在指定环境确认的内容，`—` 表示已覆盖该条核心通过条件。测试名称存在只说明测试被编译，是否通过以 CI 的工作区测试结果为准。

| 编号 | 自动化测试函数 | 验收缺口 |
| --- | --- | --- |
| S01 | `toggle_raises_a_hidden_window_then_hides_it_once_active` `hotkey_forwarding_latency_sample` `typing_retains_height_until_results_settle_and_fits_the_last_row` <a id="s01"></a> | 双平台实测热键到首帧及输入可用延迟 |
| S02 | `search_enter_waits_for_ime_commit_and_activates_the_committed_query` `esc_clears_composition_before_hiding` `blur_cancels_preedit_and_hides_without_waiting_for_ime` `native_blur_hides_an_active_panel_once_and_ignores_old_notifications` `reopen_resumes_a_shortcut_draft_but_resets_search_and_stale_status` `reopen_resumes_a_reminder_editor_until_explicit_cancellation` <a id="s02"></a> | 实机逐项确认输入法候选框跟随、组合态和七项规则，并执行[失焦检查](#blur) |
| S03 | `centers_in_the_target_work_area_including_negative_monitor_origins` `centers_appkit_points_without_double_scaling_and_fits_small_displays` <a id="s03"></a> | 双屏负坐标、跨屏移动与 100–200% 混合缩放 |
| S04 | `s04_scan_to_search_uses_display_name_and_original_stem` `s04_dispatched_application_only_enters_recents_after_success` <a id="s04"></a> | 在安装微信的桌面确认 wx 实际启动或聚焦 |
| S05 | `s05_custom_directories_support_pinyin_and_distinguish_same_name_hits` <a id="s05"></a> | 系统索引提供方及桌面异步结果融合 |
| S06 | `s06_history_requires_success_and_excludes_private_items` `s06_storage_snapshot_stale_and_frequency_decay` `recent_results_preserve_launch_order_after_restart` `expanding_examples_fits_the_empty_home_and_collapses_back` `recents_only_rejects_pointer_and_keyboard_actions_without_changing_selection` `recents_only_sizes_the_input_grid_and_results_to_the_launcher` <a id="s06"></a> | 双平台检查最近使用顺序和不同显示缩放下的布局 |
| S07 | `enter_during_index_refresh_keeps_the_selected_target` `pending_enter_does_not_survive_edits_escape_or_hiding` `selection_lock_prevents_async_batch_jump_and_long_hide_trims_cache` `fast_enter_activates_once_after_the_same_pending_query` <a id="s07"></a> | — |
| C01 | `enabling_and_resuming_skip_current_contents_but_capture_the_next_copy` `clipboard_pinned_items_respect_quota_without_auto_deletion` <a id="c01"></a> | 图片、模糊检索和跨应用纯文本粘贴 |
| C02 | `unchanged_generations_are_not_read_and_unstable_snapshots_are_discarded` `either_name_or_bundle_id_blocks_capture_even_after_switching_apps` <a id="c02"></a> | 系统剪贴板原生排除标记 |
| C03 | `a_matching_foreground_window_does_not_authorize_synthetic_input` `clipboard_history_click_copies_and_requests_manual_paste` <a id="c03"></a> | 实机快速切换前台应用时确认只复制和手动粘贴提示 |
| R01 | `reminder_creation_idempotency_body_privacy_and_due_delivery` `notification_test_double_preserves_unknown_permission_and_submission_failure` `schedule_and_edit_a_daily_reminder_from_the_window` `stale_reminder_cancellation_leaves_new_revision_intact` <a id="r01"></a> | 系统调度、实际送达与通知点击。当前已停用通知点击参数，见 [#55](https://github.com/liangmang-ai/dotools/issues/55) |
| R02 | `daily_successor_is_durable_before_the_notification_returns` `legacy_claim_without_a_daily_successor_recovers_once` `timezone_changes_retime_followers_only_and_preserve_overdue_on_restart` <a id="r02"></a> | 真机睡眠唤醒、跨时区和权限拒绝提示 |
| A01 | `a01_low_risk_persists_and_client_scoped_idempotency_is_checked_first` `end_to_end_shortcut_creation_search_execution_and_privacy_gates` <a id="a01"></a> | AI 客户端退出后，桌面打开指定网页 |
| A02 | `reminder_creation_idempotency_body_privacy_and_due_delivery` `reminder_replays_are_private_and_concurrent_retries_create_once` <a id="a02"></a> | — |
| A03 | `a03_only_live_original_draft_is_editable_and_commit_revokes_it` `a03_keyword_prefix_alias_and_hotkey_protection_checked_on_update` <a id="a03"></a> | — |
| A04 | `a04_two_clients_competing_for_same_revision_cannot_overwrite` `a04_concurrent_draft_edits_allow_exactly_one_writer` <a id="a04"></a> | — |
| A05 | `a05_lock_applies_to_all_mutations_and_builtins_are_protected` `direct_creation_and_undo_bind_revision_and_permissions_without_pending_files` <a id="a05"></a> | — |
| A06 | `a06_toggle_delete_restore_and_rollback_rebind_permissions_monotonically` <a id="a06"></a> | — |
| A07 | `disabled_missing_binary_and_startup_deadline_never_write_host_data` `running_host_lock_avoids_a_second_launch` `real_listener_rejects_bad_hello_serves_concurrent_peers_and_restarts` <a id="a07"></a> | 打包客户端在真实桌面自动唤醒隐藏宿主、托盘与设置窗口 |
| A08 | `a08_three_dry_run_targets_and_invalid_candidates_have_no_effects` `notify_dry_run_warns_that_os_permission_and_delivery_are_unchecked` <a id="a08"></a> | — |
| W01 | `w01_platform_adapter_orders_two_launches_waits_for_readiness_then_hands_over` <a id="w01"></a> | 真机确认应用窗口就绪检测 |
| W02 | `w02_irreversible_and_unknown_effects_never_repeat_or_continue` `w02_timeout_total_budget_explicit_handover_and_cancellation` `handover_stays_visible_in_operation_status_without_private_details` <a id="w02"></a> | — |
| P01 | — <a id="p01"></a> | 24 小时、至少 100 次唤出的内存、句柄、GPU 和唤醒趋势 |
| P02 | `real_listener_rejects_bad_hello_serves_concurrent_peers_and_restarts` `offline_discovery_and_validation_never_dispatch_unlisted_commands` <a id="p02"></a> | 实际断网后的本地全链路 |
| P03 | `malformed_reminders_cannot_block_due_or_history_queries_after_restart` `cached_legacy_request_replays_only_the_terminal_operation` <a id="p03"></a> | 损坏索引、插件崩溃与安全模式恢复 |

## 失焦检查 <a id="blur"></a>

1. 在 Windows 和 macOS 上唤出启动器，切到中文输入法，连续输入拼音。确认候选框出现时面板仍可见，方向键和回车只操作候选词。
2. 分别在候选框打开时和已上屏后，点击其他应用或使用 Alt+Tab、⌘Tab 切走并打字。确认面板立即隐藏，新输入只出现在前台应用。再次唤出时应能直接输入，未确认的拼音不会残留。
3. 在 macOS 创建两个桌面，分别通过快捷键和触控板切换桌面。确认面板不跟随、切回原桌面时仍隐藏，在新桌面主动唤出可正常输入。重复测试全屏应用与快速切换后立即唤起。
4. 在原桌面按 Esc 隐藏，再进入其他桌面或全屏应用，按 Option+Space 唤出。确认桌面未切走、面板未闪退，直接输入、退格和按 Esc 均生效。分别验证后台启动、首次显示和多次重新唤出。
5. 在不同分辨率、缩放比例的显示器上，确认启动器在指针所在的工作区水平居中，顶部距工作区上沿约 20%，矮屏为完整列表留出空间。反复切换空搜索、长结果和设置，确认搜索框顶部保持不动且底部不溢出。

## 打包冒烟

`python scripts/smoke-package.py <打包后的可执行文件>` 接受 Windows 暂存目录中的 `dotools.exe` 或 macOS 的 `DoTools.app/Contents/MacOS/dotools`，同目录应有配套 worker。脚本用临时配置目录启动无界面宿主，禁用应用扫描和桌面索引。通过真实 IPC 读取诊断，通过 MCP 创建并检索临时快捷指令、执行 1 毫秒延迟，修改后还原并检查运行、审计与修订记录，再以 `test_plugin` 模拟通知，最后检查代理与宿主正常退出及 worker 渲染。脚本不会投递系统通知、启动外部应用或读取系统剪贴板。

在独立测试账户的 macOS 和 Windows 桌面上，仍需从实际安装位置启动，验证热键前台唤出、失焦后重新唤出、输入和搜索、托盘入口、退出和再次启动。通知送达与点击回调需要在获得明确授权的测试环境中另行验收。
