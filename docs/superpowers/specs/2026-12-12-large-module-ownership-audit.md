# 大型模块 Ownership、测试边界与可维护性审计（阶段 6）

Date: 2026-12-12 · Branch: `docs/large-module-ownership-audit` · Scope: Stage 6 维护性评估与单一垂直切片

## 1. 背景与评估结论总览

依据 [`2026-12-11-long-term-review-and-repair.md`](../plans/2026-12-11-long-term-review-and-repair.md) 阶段 6 要求，本审计核实仓库内三处高复杂度模块的真实路径、行数、状态所有者、外部入口、任务/资源清理责任、跨线程共享锁规则、共同变更热点与现有测试边界，并给出明确的**保留现状 / 单一垂直切片**结论：

| 模块 | 实测行数 | 结论 | 核心理由 |
|---|---|---|---|
| [`crates/tetherly-node/src/runtime/screen_stream.rs`](../../../crates/tetherly-node/src/runtime/screen_stream.rs) | 7,500 行（含测试 775 行） | **保留现状** | 控制/模式/媒体/状态/DTO 已拆至 `runtime/screen_*.rs`；剩余主干为代际栅栏保护的 `attach_screen_server` / `attach_screen_client` 双会话循环与 §218-d `spawn_blocking` 编码流水线，强绑定 `Shared` 130+ 字段与阻塞池不变量，无边界拆分收益 |
| [`crates/tetherly-node/src/store.rs`](../../../crates/tetherly-node/src/store.rs) | 5,253 行（含测试 1,923 行） | **保留现状** | 36.6% 为就地单测；其余为共享 `atomic_write` 与 Win32/Unix ACL 原语的扁平 JSON/二进制策略表，无后台任务、仅 1 个进程级 `ROUTES_LOCK`，被约 49 个源文件直接引用，物理拆文件会制造高 review 噪声而无实质解耦收益 |
| [`client/src/routes/RemoteDesktop.svelte`](../../../client/src/routes/RemoteDesktop.svelte) | 2,675 行 → **2,641 行**（-34 行） | **单一垂直切片** | 核心域逻辑已抽离至 [`client/src/lib/remote/`](../../../client/src/lib/remote/)；仅 `RdPrefs` 持久化与边界校验仍内联且缺单测。已将其纯函数提取为 [`client/src/lib/remote/prefs.ts`](../../../client/src/lib/remote/prefs.ts) 与 [`client/src/lib/remote/prefs.test.ts`](../../../client/src/lib/remote/prefs.test.ts)，Svelte 状态机与 DOM 语义零变更，其余组件主体保留现状 |

---

## 2. 模块一：`crates/tetherly-node/src/runtime/screen_stream.rs`

### 2.1 基本信息与状态所有者
- **真实路径与行数**：`crates/tetherly-node/src/runtime/screen_stream.rs`，**7,500 行**（458,471 字节；生产代码第 1–6724 行，`#[cfg(test)] mod wave2_track1_tests` 第 6725–7500 行）。
- **状态所有者与核心数据结构**：
  - 本文件为 `impl Node` 的子模块方法集，真正状态全部归属 [`crates/tetherly-node/src/runtime.rs`](../../../crates/tetherly-node/src/runtime.rs) 中的 `struct Shared`（第 543 行起），由 `Node` 持有 `Arc<Shared>`：
    - **会话注册与代际栅栏**：`screen_registration: AsyncMutex<()>`、`screen_session_gen: AtomicU64`、`screen_channel_gen`、`screen_client_gen`。
    - **传输槽位与对端标识**：`screen_out: AsyncMutex<Option<mpsc::Sender<InnerFrame>>>`、`screen_ctl: AsyncMutex<Option<mpsc::Sender<ControlMsg>>>`、`screen_client_out: AsyncMutex<Option<mpsc::Sender<InnerFrame>>>`、`screen_peer: Mutex<Option<DeviceId>>`、`bound_screen: AtomicU16`、`screen_last_error: Mutex<Option<String>>`。
    - **发送端抓屏/编码/流控**：`screen_engine: Mutex<ScreenSender>`、`screen_source: Arc<dyn ScreenSource>`、`screen_encode_codec: Option<Arc<NegotiatedCodec>>`、`screen_full_frame_codec: RwLock<Option<Arc<dyn ScreenCodec>>>`、`screen_damage_tracker: Mutex<ScreenDamageTracker>`、`screen_prev_frame: Mutex<Option<Vec<u8>>>`、`screen_interval: Mutex<ScreenIntervalTracker>`、`screen_pump_wake: Arc<Notify>`、`screen_streaming_active: AtomicBool`、首帧自适应标志（`screen_bitrate_applied`、`screen_fps_applied`、`screen_scale_applied`、`screen_profile_applied`）。
    - **接收端解码与 HTTP/IPC 长轮询缓存**：`screen_codec`、`screen_codec_h264`、`screen_sink`、`screen_observer: Mutex<MemoryScreenSink>`、`screen_embedded_viewer: AtomicBool`、`screen_last_frame: Mutex<Option<ScreenFrame>>`、`screen_frame_gen: AtomicU64`、`screen_frame_notify: Arc<Notify>`、`screen_last_h264: Mutex<VecDeque<(u64, H264AccessUnit)>>`、`screen_last_h264_idr: Mutex<Option<H264AccessUnit>>`、`screen_h264_discontinuity: AtomicBool`、`screen_h264_gen: AtomicU64`、`screen_h264_notify: Arc<Notify>`、`screen_h264_consumer_last_ms: AtomicU64`、`screen_h264_last_keyframe_request_ms: AtomicU64`、`screen_rx_stats: Mutex<ScreenStats>`、`screen_seq_trace`、`screen_last_rx_codec_tag: AtomicU8`、`screen_remote_displays`、`screen_active_display_rect`。
    - **音频、录制、叠加层与高级编码管线（ADR-087 至 ADR-126）**：`screen_audio()`、`screen_recording`、`screen_peer_recording`、`screen_watermark`、`screen_annotations`、`screen_whiteboard`、`screen_laser_pointer`、`screen_roi`、`screen_color_mode`、`screen_delta_config`、`screen_quality_metric_config`/`state`、`screen_qoe_controller`、`screen_pir_config`、`screen_ltr_config`、发送/接收参考画布（`screen_sender_*_canvas`、`screen_receiver_*_canvas`、`screen_receiver_back_buffer`）、`screen_svc_config`、`screen_motion_config`、`screen_tile_config`、`screen_tile_cache_dict`/`receiver`、`screen_focus_config`、`screen_tile_palette_config`、`screen_tile_predict_config`、`screen_tile_present_config`、`screen_tile_nack_config`/`screen_tile_resend_buffer`、`screen_tile_saliency_config`、`screen_tile_lod_config`、`screen_tile_batch_config`/`receiver_state`、`screen_tile_motion_config`，以及 `screen_playout_*`、`screen_cursor_*`、`screen_harq_mode`、`screen_twcc_*`、`screen_probe_*`、`screen_sync_*`、`screen_latency_*`、`screen_tuning_*`、§218-d 线程池审计槽（`screen_encode_thread`、`screen_inline_encode_thread`）。
  - **模块内局部辅助函数**：`h264_annex_b_is_idr`、`caps_advertise_h264`、`encode_pump_outbound`、`pack_h264_chunk`、`claim_h264_keyframe_request`、`record_encode_thread`。

### 2.2 外部入口
- **传输监听与连接建立**：`accept_screen`（由 `runtime/lifecycle.rs`、`runtime/overlay.rs`、`runtime/relay.rs` 调用，按 `SCREEN_ROLE_SOURCE_CAP` 分流至 `attach_screen_client` 或 `attach_screen_server`）、`open_screen`（由 `runtime/remote_session.rs`、`runtime/screen_control.rs` 调用）。
- **推帧泵与帧率步调**：`screen_send_frame`、`screen_pump_notify`、`screen_is_streaming`、`screen_is_pacing_ready`、`screen_pacing_sleep_duration`（由 `bin/tetherly/cmd_core.rs` 推帧循环调用）。
- **控制信令、画质预设与外部注入**：`send_screen_control`（由 `runtime/screen_control.rs`、`runtime/screen_mode.rs`、`runtime/screen_media.rs` 调用）、`screen_apply_remote_preset`（由 `runtime/remote_session.rs` 与 `uihttp/v1/input_continuity.rs` 调用）、`push_external_h264_frame`（由 `runtime/remote_session.rs` AirPlay 2 旁路注入）、`send_screen_audio_frame`、`remote_session_audio_status`、`patch_remote_session_audio`（由 `uihttp/v1/screen.rs` 与 `uihttp/v1/mod.rs` 调用）。
- **HTTP/IPC 视频帧长轮询**：`wait_screen_h264_chunk`（对应 `GET /api/v1/screen/frame/h264`）与 `wait_screen_frame_rgba`（对应 `GET /api/v1/screen/frame`，均在 `uihttp/v1/screen.rs` 调用）。
- **状态查询与重置**：`screen_state`、`screen_stats`、`screen_rx_stats`、`screen_seq_trace`、`screen_latency_p95_us`、`screen_sink_snapshot`、`screen_encode_thread_report`、`reset_screen_encoder_to_cfg`、`reset_screen_frame_buffers`、`cleanup_stale_reverse_mirror_for_peer`（由 `runtime/screen_status.rs`、`runtime/screen_control.rs`、`runtime/screen_media.rs`、`runtime/remote_session.rs`、`runtime/trust.rs`、`runtime/input/session.rs` 调用）。

### 2.3 任务与资源清理责任
- `attach_screen_server`（第 268–1371 行）：通过 `tokio::spawn`（第 367 行）持有 `ActiveSession`、`DesktopAudioCapture`（`_audio_capture`）、可选 `DesktopAudioPlayer` 与 `shutdown` watch 订阅。退出路径（`shutdown`、`send_error`、`outbound_closed`、`recv_error`）先获取 `screen_registration.lock().await`，仅当 `screen_session_gen == my_gen` 时调用 `engine.on_peer_gone()`、清空 `screen_peer`/`screen_out`/`screen_privacy_*`/`screen_peer_recording`/`screen_peer_watermark_enforced`/`screen_active_display_rect`，随后调用 `reset_screen_encoder_to_cfg()`、`reset_screen_frame_buffers()` 并广播 `UiEvent::screen_state_changed`。
- `attach_screen_client`（第 1376–3696 行）：通过 `tokio::spawn`（第 1450 行）持有 `ActiveSession`、`ScreenReceiver`、`ScreenAssembler`、5ms `playout_ticker`、可选 `DesktopAudioPlayer`。退出路径（`shutdown`、`receiver_error`、`decode_task_error`、`fec_error`、`assembler_error`、`must_understand_error`、`recv_error`）先执行 `receiver.on_peer_gone()`，再在 `screen_registration` 锁内比对 `screen_session_gen == my_client_gen`，刷新最终 `playout/cursor/rx/seq_trace/sync` 统计、清空 `screen_peer`/`screen_ctl`/`screen_client_out`/隐私/远端显示器缓存、重置首帧自适应标志、关闭 `screen_sink`、调用 `reset_screen_frame_buffers()`、清零音频计数、调用 `cleanup_stale_reverse_mirror_for_peer` 并广播 `UiEvent::screen_state_changed("idle", false, None)`。
- `screen_send_frame`（第 3788–4052 行）：对 `tokio::task::spawn_blocking(move || grab_task.grab())` 施加 `SCREEN_GRAB_TIMEOUT`（10 秒）硬超时，超时时调用 `source.interrupt()` 防止阻塞设备管道卡死推帧泵。
- `reset_screen_frame_buffers`（第 3741–3783 行）：会话结束时统一释放全量 sender/receiver 参考画布、`screen_prev_frame`、`screen_last_frame`、`screen_last_h264`、`screen_last_h264_idr`、`screen_tile_cache_*` 与 `screen_tile_resend_buffer`。

### 2.4 跨线程共享字段与锁规则
- **代际注册锁**：`screen_registration: AsyncMutex<()>` 串行化建连注册与退出清理，规则：**检查 `my_gen`/`my_client_gen` 并清理会话槽期间严禁 `.await`**，防止旧任务晚退误删新会话状态。
- **AsyncMutex 通道槽**：`screen_out`、`screen_ctl`、`screen_client_out` 均为 `tokio::sync::Mutex`，规则为 **`.lock().await.clone()` 后立即释放锁**，再发送帧或获取 `screen_engine` 锁（如 `send_screen_frames` 在无 `tx` 时才回滚 `screen_engine` in-flight）。
- **Sync 锁与原子量**：`screen_engine`、`screen_peer`、`screen_last_frame`、`screen_last_h264`、`screen_last_h264_idr`、`screen_prev_frame`、`screen_damage_tracker`、`screen_rx_stats` 等使用 `std::sync::Mutex`；流水线配置与参考画布使用 `std::sync::RwLock`；`claim_h264_keyframe_request` 使用 `AtomicU64` CAS 实现每节点 500ms 去抖。
- **§218-d 阻塞池契约**：`grab`、`encode_pump_outbound`、`send_screen_frames` 中的 Reed-Solomon FEC 分片编码、`attach_screen_client` 解压解码、以及 `wait_screen_frame_rgba` 的 BGRA/RGBA 打包全部运行在 `tokio::task::spawn_blocking` 中，仅访问 `std::sync` 锁与原子量（不 `.await`、不碰 `AsyncMutex`），由 `record_encode_thread` 监控是否发生调度器线程回退。

### 2.5 共同变更热点（`git log -n 15 --oneline`）
- 最近提交：`2e314cc`、`701106c`、`650ab8d`、`ac58f2a`、`69890c8`、`071a843`、`a6d20cc`、`8205c9d`、`f71f5a4`、`8d505a9`、`e6f3e89`、`abdf32e`、`496a8ad`、`fbeaf58`、`de4fac4`。
- 高频共变文件：`crates/tetherly-node/src/runtime.rs`、`crates/tetherly-node/src/runtime/lifecycle.rs`、`crates/tetherly-node/src/runtime/relay.rs`、`crates/tetherly-node/src/runtime/remote_session.rs`、`crates/tetherly-core/src/screen/wire.rs`、`crates/tetherly-node/src/screen/audio.rs`、`client/src/routes/RemoteDesktop.svelte`、以及 Android `ProjectionService.kt` / `AudioEngine.kt`。

### 2.6 现有测试套件与覆盖边界
- 文件内测试：`#[cfg(test)] mod wave2_track1_tests`（**11 个测试**），覆盖 H.264 关键帧按节点去抖、Squelch 跳过压缩与 `force_idr`、`wait_screen_h264_chunk` 封包与关键帧请求、ZeroLatency 立即播放与 `auto` 预设、`TYPE_SCREEN_DISPLAYS` 同步/切换、H.264 60 帧环形缓冲溢出标志与冷启动 IDR 缓存恢复、叠加层抑制 H.264、步调休眠计算、未知可选帧兼容忽略。
- 关联测试：`runtime/domain_tests.rs`（含 8 个 `screen_*` 测试，共 32 个测试）、`runtime/remote_session.rs`（8 个测试）、`runtime/screen_media.rs`（3 个测试）、`runtime/lifecycle.rs`（18 个测试）、`uihttp/v1/screen.rs`（1 个测试）、`screen.rs`（36 个测试）。
- 边界限制：真实硬件采集/编解码/音频设备（DXGI、`MacSource`、`X11Source`、`DesktopAudioCapture`/`Player`）属于 `Manual-required`；CI 全靠 `MemoryScreenSource`、`CountingCodec` 与回环 TCP `ActiveSession`。

### 2.7 可维护性结论：**保留现状**
`runtime` 已将控制授权（`screen_control.rs`，1,727 行）、编码与流控模式（`screen_mode.rs`，1,810 行）、媒体叠加层（`screen_media.rs`）、状态汇总（`screen_status.rs`，905 行）与 DTO（`screen_dto.rs`）分离。`screen_stream.rs` 剩下的体积主要来自服务端/客户端两套与 `screen_registration` 代际锁深度耦合的事件循环（`attach_screen_server`、`attach_screen_client`）以及必须保持纯同步阻塞池约束的 `encode_pump_outbound`。在没有明确缺陷驱动的情况下强行拆分，不仅无法产生独立的单测边界，还会抬高代际清理与阻塞池回归的评审风险。

---

## 3. 模块二：`crates/tetherly-node/src/store.rs`

### 3.1 基本信息与状态所有者
- **真实路径与行数**：`crates/tetherly-node/src/store.rs`，**5,253 行**（178,953 字节；生产代码第 1–3330 行，`#[cfg(test)] mod tests` 第 3331–5253 行）。
- **状态所有者与数据结构**：
  - 本模块本身无长期内存状态，作为 `<data_dir>`（`default_data_dir()` 解析 `TETHERLY_DATA_DIR` / `LOCALAPPDATA` / `HOME/.local/share/tetherly` / `.tetherly`）与 `send_staging_dir()` 的持久化层。
  - 定义并管理约 30 项配置文件常量与对应 Schema：`IDENTITY_FILE`、`TRUST_FILE`、`NODE_NAME_FILE`、`ROUTES_FILE`、`BLOCKED_FILE`、`PROFILES_FILE`、`AUTO_ACCEPT_POLICY_FILE`/`AUTO_ACCEPT_FILE`、`CLIPBOARD_POLICY_FILE`、`HANDOFF_POLICY_FILE`、`HANDOFF_INBOX_FILE`、`MEDIA_POLICY_FILE`、`BATTERY_POLICY_FILE`、`LOCATOR_POLICY_FILE`、`ACTIONS_FILE`、`ACTION_POLICY_FILE`、`FOCUS_POLICY_FILE`、`TOPOLOGY_LAYOUT_FILE`、`TOPOLOGY_POLICY_FILE`、`INPUT_POLICY_FILE`、`HOTKEYS_FILE`、`VIRTUAL_DISPLAY_POLICY_FILE`、`AUDIO_ROUTING_POLICY_FILE`、`CAMERA_POLICY_FILE`、`MICROPHONE_POLICY_FILE`、`BENCH_POLICY_FILE`、`BANDWIDTH_PROFILES_FILE`、`GESTURE_MAP_FILE`、`PEER_NAMES_FILE`、`RELAY_CONFIG_FILE`、`UPDATE_CONFIG_FILE`，以及统一错误枚举 `NodeStoreError`。
  - 提供底层目录权限与原子落盘原语：`ensure_dir`、`ensure_private_dir`、`set_private_directory_acl`、`grant_identity_file_system_read`、`atomic_write`。

### 3.2 外部入口
- 通过 `crates/tetherly-node/src/lib.rs` 公开 `pub mod store;` 并向 crate 顶层 re-export 常用配置类型与 `load_*`/`save_*` 函数；同时在 `crates/tetherly-node/src/` 内被约 **49 个文件**直接引用（含 `cred.rs`、`runtime.rs`、`runtime/lifecycle.rs`、`runtime/*.rs`、`runtime/input/*.rs`、`uihttp/v1/*.rs`、`apiv1/model.rs`、`platform/*.rs`、`bin/tetherly/main.rs`、`cli_common/cmd_service.rs`）。
- 对外入口遵循统一同步契约：`load_<domain>(dir: &Path) -> T`（缺省或损坏时回退默认值，少数安全关键入口如 `load_or_create_identity`、`load_trust`、`try_load_routes` 返回 `Result<_, NodeStoreError>`）、`save_<domain>(dir: &Path, &T) -> Result<(), NodeStoreError>`，以及路由/黑名单增量修改函数（`remember_route`、`forget_route`、`add_blocked_peer`、`remove_blocked_peer`、`is_peer_blocked`、`clamp_update_check_interval_secs`）。

### 3.3 任务与资源清理责任
- **无后台任务**：纯同步文件 I/O，不 spawn 任何 tokio 任务或线程，不持有定时器。
- **临时文件与失败清理**：`atomic_write` 使用 `ATOMIC_WRITE_SEQ` + PID 生成唯一临时文件名 `.<name>.<pid>.<seq>.tmp`（Unix 下创建即设为 `0o600`），写入并 `sync_all()` 后执行 `fs::rename`，任一步骤失败立即 `fs::remove_file(&tmp)`，成功后再调用 `restrict_file`（Unix `0o600` / Windows `grant_identity_file_system_read`）。
- **Win32 ACL 资源释放**：`set_private_directory_acl`、`current_user_sid`、`grant_identity_file_system_read` 中的 `unsafe` Win32 API 调用在所有分支上配对释放 `LocalFree(acl)`、`LocalFree(old_sd)`、`CloseHandle(token)`（特别注明不释放 `GetNamedSecurityInfoW` 返回的内部指针 `old_acl`）。
- **损坏文件保护（Fail-closed）**：`load_blocked` 遇到截断/损坏 JSON 时保留 `blocked.json.corrupt` 备份并通过 `salvage_blocked` 抢救所有 `tdev_*` ID；`try_load_routes` 将解析错误向上传播，避免 `remember_route`/`forget_route` 覆盖损坏的 `routes.json`。

### 3.4 跨线程共享字段与锁规则
- 全文件仅有两个进程级共享原语：
  - `ATOMIC_WRITE_SEQ: AtomicU64`（Relaxed 自增，保证同进程并发写临时文件名唯一）。
  - `ROUTES_LOCK: std::sync::Mutex<()>`（串行化 `save_routes`、`remember_route`、`forget_route` 的“读-改-写”临界区，使用 `unwrap_or_else(|e| e.into_inner())` 恢复毒化锁）。
- 其余所有策略对象的运行时缓存均由 `runtime.rs` 的 `Shared` 持有，不由 `store.rs` 维护。

### 3.5 共同变更热点（`git log -n 15 --oneline`）
- 最近提交：`130600d`、`b65bb03`、`304e14a`、`ae2c4c7`、`f71f5a4`、`e6f3e89`、`f048325`、`4ba0285`、`fbeaf58`、`aa29d16`、`7e3a5c1`、`217962e`、`903e4b5`、`985485b`、`7c9eb9e`。
- 高频共变文件：`crates/tetherly-node/src/runtime/lifecycle.rs`、`crates/tetherly-node/src/uihttp/v1/*.rs`、`crates/tetherly-api/src/*.rs`、`crates/tetherly-node/src/apiv1/model.rs`、`crates/tetherly-node/src/runtime/input/lock_hotkeys.rs`、`crates/tetherly-node/src/runtime/updater.rs`。变更模式高度单一：每项新子系统策略新增对应结构体、`load/save` 函数与往返单测。

### 3.6 现有测试套件与覆盖边界
- 文件内测试：`#[cfg(test)] mod tests`（第 3331–5253 行，**1,923 行**，**33 个测试**），覆盖损坏 `blocked.json` 抢救、损坏 `routes.json` 错误透传、`atomic_write` 异常清理与私有权限、identity/trust 往返、剪贴板策略 v1→v2 迁移及全部策略表的序列化/匹配逻辑。
- 关联测试：`cred.rs`（7 个测试）、`runtime/domain_tests.rs`、`runtime/input/tests.rs`、`runtime/lifecycle.rs`、`runtime/updater.rs`。

### 3.7 可维护性结论：**保留现状**
`store.rs` 虽总长达 5,253 行，但 36.6% 为就地单测，生产代码结构高度同质、低耦合、零异步任务、仅 1 把局部锁，且是约 49 个源文件与 `lib.rs` 公开 API 的稳定汇聚点。将各独立 JSON 策略拆成二十余个小文件不会带来新的测试边界或并发安全性提升，反而增加导入路径与 re-export 的维护成本，收益远小于评审噪声。

---

## 4. 模块三：`client/src/routes/RemoteDesktop.svelte`

### 4.1 基本信息与状态所有者
- **真实路径与行数**：`client/src/routes/RemoteDesktop.svelte`，评估前 **2,675 行**（89,548 字节）；完成 `RdPrefs` 垂直切片后为 **2,641 行**（减少 34 行）。
- **状态所有者与数据结构**：
  - Svelte 5 路由组件，通过 `$props()` 接收 `devices`、`api`、`transport`、`linkState`、`linkDetail`、`initialPeer`、`onPeerConsumed`、`onActiveChange`。
  - `$state` / `$derived` 持有的四类本地状态：
    1. **会话与连接偏好**：`selectedPeer`、`preset`、`keymap`、`keyboardEnabled`、`viewOnly`、`hideLocalCursor`、`autoReconnect`、`zoomPct`、`fitToContainer`、`status`、`screenStats`、`displays`、`activeDisplayId`、`clipSyncMode`、`audioActive`、`audioBusy`、`sessionAudioMuted`、`sessionAudioBusy`、`restartingDaemon`、`busy`。
    2. **重连与栅栏计数**：`sessionEpoch`、`sessionGen`、`userStopped`、`autoReconnectAttempts`、`autoReconnectWaiting`、`autoReconnectTimer`、`consecutiveTransportErrors`、`unexpectedDisconnect`、`lastStreamError`、`lastErrorPeer`。
    3. **渲染与解码状态**：`frameSeq`、`frameWidth`、`frameHeight`、`measuredFps`、`measuredKbps`、`decoderMode`（`"HW/WebCodecs" | "RGBA"`）、`webcodecsFallback`、`streamStalled`、`lastFrameAtMs`、`frameFreezeRecovering`、`freezeKeyframeRequested`、`shellEl`、`stageEl`、`canvasEl`、`imeInputEl`、`imageDataCache`、`activeWcPlayer`、`cachedCanvasBox`。
    4. **输入与交互浮层**：`RemoteInputQueue`（`inputQueue`）、`WheelAccumulator`（`wheelAcc`）、`spaceHeld`、`panDidDrag`、`panState`、`isImeComposing`、`imeCommitSuppressUntil`、`suppressEscapeKeyup`、`activePopover`、`tuneFps`/`tuneScale`/`tuneBitrateKbps`/`tuneProfile`、`textDraft`、`dragOver`、`htmlDragDepth`、`sendingDropFiles`。

### 4.2 外部入口
- `<script module lang="ts">` 重导出：`enqueueRemoteInput`、`deriveRemoteErrorBanner`、`runH264FramePump`、`runScreenFramePump`、`STREAM_STALL_MS`、`RemoteErrorBanner`。
- 路由宿主：由 [`client/src/App.svelte`](../../../client/src/App.svelte) 挂载并绑定 `initialPeer`、`onPeerConsumed`、`onActiveChange`。
- HTTP / Tauri IPC 入口：经 `api.*` 调用远端会话、帧流（`fetchScreenFrame`、`fetchScreenH264Frame`）、输入队列（`sendRemoteInput`）、多显示器切换（`screenDisplays`、`screenSwitchDisplay`）、画质与关键帧（`patchRemotePreset`、`screenStatus`、`screenKeyframe`、`screenSnapshot`）、剪贴板与音频（`syncClip`、`clipPolicy`、`audioStatus`、`audioAttach`、`audioDetach`、`getRemoteSessionAudio`、`patchRemoteSessionAudio`）及文件发送（`sendClientFile`、`sendFile`）；经 `transport?.setFullscreen` / `__TAURI__` 调用 `set_fullscreen` 与 `stage_send_files`；经 `listenFileDrops`、`reconnectDaemon`、`restartDaemonService` 对接 Tauri Shell 桥接。
- DOM 事件入口：指针（`onPointerMove`/`Down`/`Up`/`Cancel`）、滚轮（`onWheel`）、键盘与 IME（`onKeyEvent`、`onImeCompositionEnd`、`onCanvasFocusOut`）、拖放（`onStageDrop`）与全屏 HUD/Popover 控件。

### 4.3 任务与资源清理责任
- 每个 Svelte `$effect` 均返回确定性清理函数：
  - **双通道帧泵 `$effect`**：置位 `cancelled = true`、`ctrl.abort()`、销毁 `activeWcPlayer`（`player.dispose()`）、清空 `inputQueue` 与 `wheelAcc`（`clearInputQueueState()`）、置空 `imageDataCache`、并发送 `release_all` 防止粘滞按键。
  - **定时器与监听器 `$effect`**：1500ms 会话状态轮询、1000ms 冻结看门狗、1500ms 遥测轮询、显示器列表退避重试定时器、首帧超时（`STREAM_STALL_MS`）定时器、自动重连退避定时器、全屏 HUD 自动隐藏定时器、Popover 外部点击/Esc 捕获监听、`ResizeObserver` + `resize` + `scroll`（失效 `cachedCanvasBox`）、`listenFileDrops` 取消订阅、`fullscreenchange`/`visibilitychange`/`blur`/`keydown`/`keyup` 全局监听，以及组件卸载时退出全屏（`exitFullscreen()`）。

### 4.4 跨线程共享字段与锁规则
- 运行在单线程 WebView 主循环中，并发风险主要来自异步请求乱序与 `$effect` 重建竞态，通过以下栅栏保证顺序性：
  - `sessionEpoch`：在 `remoteSession` 挂载同步、1500ms 轮询、`refreshDisplays`、`doStartSession`、`stopSession` 中用于丢弃过期响应；`RemoteInputQueue` 内部 `_epoch` 防止旧会话输入重试污染新会话。
  - `sessionGen` + `cancelled` + `AbortController`：驱动帧泵严格按连接身份与解码路径（`preferH264`）重建，避免对 `frameSeq` 建立响应式依赖导致每帧重建流。
  - `cachedCanvasBox`：仅在视口/缩放/全屏/滚动/拖拽变更时失效，避免 `pointermove` 高频触发同步布局回流。

### 4.5 共同变更热点（`git log -n 15 --oneline`）
- 仓库历史共 11 次提交：`071a843`、`d112501`、`f048325`、`4ba0285`、`abdf32e`、`496a8ad`、`f56a57a`、`fbeaf58`、`de4fac4`、`4045738`、`36a7771`。
- 高频共变文件：`client/src/lib/remote/*`（`keymap.ts`、`pump.ts`、`webcodecs.ts`、`phoneMirror.ts`、`inputQueue.ts`）、`client/src/lib/api/client.ts`、`client/src/lib/api/gen/api.ts`、`client/src/lib/flows.test.ts`、`client/src/routes/PhoneMirror.svelte`、`client/src-tauri/src/*`。

### 4.6 现有测试套件与覆盖边界
- 组件级集成测试：[`client/src/routes/RemoteDesktop.test.ts`](../../../client/src/routes/RemoteDesktop.test.ts)（**7 个测试**，728 行），覆盖 WebCodecs H.264 与 RGBA 无缝降级、`runH264FramePump` 回退、多显示器与画质微调/键位映射、全屏与 `Shift+Esc`/快捷键/CJK IME、只读锁定/侧键/黑边防护/逻辑缩放/剪贴板/截图/拖拽/遥测、H.264→Lossless `initialSeq=0` 重置、文本切片与卸载退出全屏。
- 纯逻辑单元测试（[`client/src/lib/remote/`](../../../client/src/lib/remote/)）：`keymap.test.ts`（8 个测试）、`phoneMirror.test.ts`（8 个测试）、`pump.test.ts`（11 个测试）、`webcodecs.test.ts`（7 个测试），以及本次新增的 `prefs.test.ts`（5 个测试）。
- 应用级流测试：`client/src/lib/flows.test.ts`（22 个测试）。

### 4.7 可维护性结论与单一垂直切片：**单一垂直切片（已落地 `RdPrefs` 纯逻辑提取）**

#### 切片评估依据
`RemoteDesktop.svelte` 此前已将输入队列、键位映射、帧泵与 WebCodecs 解码抽至 `client/src/lib/remote/`，但仍内联着约 45 行 `RdPrefs` 持久化与校验逻辑（`RD_PREFS_KEY = "tetherly-rd-prefs"`、`loadRdPrefs`、`saveRdPrefs`、`zoomPct` `[50, 200]` 边界回退、布尔/字符串类型守卫），与 [`client/src/lib/remote/phoneMirror.ts`](../../../client/src/lib/remote/phoneMirror.ts) 中的 `loadPhoneMirrorSensitivity` / `savePhoneMirrorSensitivity` 属于完全对等的可测纯边界，且原先缺乏独立单元测试。

#### 实施范围与等价性保证
1. 新增 [`client/src/lib/remote/prefs.ts`](../../../client/src/lib/remote/prefs.ts)：导出 `RD_PREFS_KEY`、`RD_ZOOM_MIN`（50）、`RD_ZOOM_MAX`（200）、`RD_ZOOM_DEFAULT`（100）、`RD_DEFAULT_KEYMAP`（`"auto"`）、`RdPrefs`、`ResolvedRdPrefs`、`loadRdPrefs`、`resolveRdPrefs` 与 `saveRdPrefs`。
   - 严格保持原有精确语义：`zoomPct` 超出 `[50, 200]` 或非数字时**回退至 `100`**（而非 clamp 到边界）；`fitToContainer` 未定义时默认 `true`；`keymap` 非字符串时回退 `"auto"`；损坏 JSON / 非对象 / 存储配额异常均静默安全降级；支持注入 `storage` 便于无全局副作用单测。
2. 新增 [`client/src/lib/remote/prefs.test.ts`](../../../client/src/lib/remote/prefs.test.ts)：共 5 个单元测试，覆盖空/不可用存储默认值、损坏 JSON 与非对象防御、`zoomPct` 边界 `[50, 200]` 与非法类型回退、全字段类型校验与存储配额异常往返。
3. 最小化更新 [`client/src/routes/RemoteDesktop.svelte`](../../../client/src/routes/RemoteDesktop.svelte)：引入 `loadRdPrefs`、`resolveRdPrefs`、`saveRdPrefs` 初始化 `$state`（`keymap`、`hideLocalCursor`、`autoReconnect`、`zoomPct`、`fitToContainer`）并在原 `$effect` 中调用 `saveRdPrefs`；零 DOM 结构变更、零响应式语义变更、零状态机变更；其余组件主体保留现状。

---

## 5. 验证证据

在隔离工作树（分支 `docs/large-module-ownership-audit`）执行以下检查并全部通过：

1. 前端类型检查与单测（`(cd client; corepack pnpm check; corepack pnpm test)`）：
   - `svelte-check --tsconfig ./tsconfig.json`：`svelte-check found 0 errors and 0 warnings`（退出码 `0`）。
   - `vitest run`：`Test Files 20 passed (20)`、`Tests 195 passed (195)`（退出码 `0`），其中包含 `src/lib/remote/prefs.test.ts`（5 个测试）与 `src/routes/RemoteDesktop.test.ts`（7 个测试）。
2. 格式、编码与链接检查：UTF-8 无 BOM、Markdown 相对路径全部解析至仓内真实文件、`git diff --check` 无输出且退出码 `0`。
