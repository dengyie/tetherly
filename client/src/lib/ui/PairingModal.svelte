<script lang="ts">
  // In-client pairing modal combining awesome-ui Modal (backdrop/Esc/ARIA),
  // SegmentedControl (#265), StatusIndicator, ProgressBar, AlertBanner, and EmptyState.
  import { untrack } from "svelte";
  import type { Api } from "../api/client";
  import type { Device, PinGrant } from "../api/gen/api";
  import {
    buildPairDialTarget,
    copyToClipboard,
    normalizeDialRequest,
    pairUriContainsRelayToken,
    parsePairDialTargets,
    parsePairingUri,
    type PairingDialPrefill,
  } from "../pairing";
  import { encodeQrMatrix, qrMatrixToSvgPath } from "../qr";
  import { supportsPhoneMirror } from "../remote/phoneMirror";
  import { deviceDisplayName, type DevicesState } from "../stores/devices";
  import type { PairingState } from "../stores/pairing";
  import type { LinkState } from "../transport/transport";
  import AlertBanner from "./AlertBanner.svelte";
  import EmptyState from "./EmptyState.svelte";
  import Icon from "./Icon.svelte";
  import ProgressBar from "./ProgressBar.svelte";
  import SegmentedControl from "./SegmentedControl.svelte";
  import StatusIndicator from "./StatusIndicator.svelte";
  import { pushToast, withToast } from "./toast";

  let {
    open = $bindable(false),
    initialTab = "scan" as "scan" | "dial",
    prefill = null as PairingDialPrefill | null,
    devices,
    pairing,
    link = "live" as LinkState,
    api,
    onclose,
    onOpenDevice,
    onOpenPhoneMirror,
  }: {
    open?: boolean;
    initialTab?: "scan" | "dial";
    prefill?: PairingDialPrefill | null;
    devices: DevicesState;
    pairing: PairingState;
    link?: LinkState;
    api: Api;
    onclose?: () => void;
    onOpenDevice?: (peerId: string) => void;
    onOpenPhoneMirror?: (d: Device) => void;
  } = $props();

  let tab = $state<"scan" | "dial">("scan");
  let pin = $state("");
  let pinGrant = $state<PinGrant | null>(null);
  let pinBusy = $state(false);
  let totalWindowSecs = $state(180);
  let remainingSecs = $state(0);
  let pinInputEl: HTMLInputElement | undefined = $state();

  let dialTarget = $state("");
  let dialCandidateTargets = $state<string[]>([]);
  let dialPin = $state("");
  let dialPinEl: HTMLInputElement | undefined = $state();
  let dialBusy = $state(false);
  let prefillPeerName = $state("");
  let relayMismatchWarning = $state<string | null>(null);
  let dialedTargetOnSubmit = $state<string | null>(null);

  async function verifyPrefillRelay(expectedRelay: string) {
    if (link !== "live" || typeof api.relayStatus !== "function") {
      relayMismatchWarning = null;
      return;
    }
    try {
      const rs = await api.relayStatus();
      if (!rs.enabled) {
        relayMismatchWarning = `配对链接指定了盲中继（${expectedRelay}），但本机盲中继未启用；若直连失败请在「设置 → 网络」启用同一中继服务器。`;
      } else if ((rs.addr ?? "").trim() !== expectedRelay) {
        relayMismatchWarning = `配对链接指定的中继为 ${expectedRelay}，与本机当前配置（${rs.addr?.trim() || "未填写"}）不一致；跨网中继配对要求双方使用同一中继。`;
      } else {
        relayMismatchWarning = null;
      }
    } catch {
      relayMismatchWarning = null;
    }
  }

  // Baseline ALL trusted (non-blocked) peer IDs so an already-paired offline device
  // waking up never falsely triggers "已成功配对并连接".
  let baselineTrustedIds = $state(new Set<string>());
  let baselineOnlineIds = $state(new Set<string>());
  let pairedDevice = $state<Device | null>(null);

  const untrusted = $derived(
    [...devices.byId.values()].filter((d) => !d.trusted && !d.blocked),
  );
  const pinActive = $derived(pairing.pairing?.pin_active === true);
  const effectivePinActive = $derived((pinActive && remainingSecs > 0) || Boolean(pin));
  const pinPct = $derived(
    effectivePinActive && totalWindowSecs > 0
      ? Math.min(100, Math.round((remainingSecs / totalWindowSecs) * 100))
      : 0,
  );
  const qrSvg = $derived.by(() => {
    if (!pin || !pinGrant?.pair_uri) return null;
    const matrix = encodeQrMatrix(pinGrant.pair_uri);
    return matrix ? qrMatrixToSvgPath(matrix) : null;
  });
  const qrContainsRelayToken = $derived(pairUriContainsRelayToken(pinGrant?.pair_uri));

  async function runPin(op: () => Promise<PinGrant | null>) {
    pinBusy = true;
    try {
      let rep: PinGrant | null = null;
      const ok = await withToast(async () => {
        rep = await op();
      });
      if (ok) {
        if (rep) {
          const granted: PinGrant = rep;
          pin = granted.pin;
          pinGrant = granted;
          if (typeof granted.expires_in_secs === "number" && granted.expires_in_secs > 0) {
            remainingSecs = granted.expires_in_secs;
            totalWindowSecs = Math.max(granted.expires_in_secs, 60);
          }
        } else {
          pin = "";
          pinGrant = null;
          remainingSecs = 0;
        }
      }
    } finally {
      pinBusy = false;
    }
  }

  async function ensurePinArmed() {
    if (pinBusy || link !== "live") return;
    await runPin(async () => {
      if (untrack(() => pairing.pairing?.pin_active === true)) {
        try {
          return await api.pin();
        } catch {
          return await api.rotatePin();
        }
      }
      return await api.rotatePin();
    });
  }

  const rotatePin = () => runPin(() => api.rotatePin());
  const revokePin = () =>
    runPin(async () => {
      await api.revokePin();
      return null;
    });

  function matchesDialedPeer(d: Device, rawTarget: string): boolean {
    const t = rawTarget.trim();
    if (!t) return false;
    if (d.id === t || d.name === t || d.addr === t) return true;
    const host = t.replace(/^\[([^\]]+)\](?::\d+)?$/, "$1").replace(/:(\d+)$/, "");
    return Boolean(host && (d.addr === host || d.id === host));
  }

  let wasOpen = false;
  let lastAppliedPrefill: PairingDialPrefill | null = null;
  $effect(() => {
    const isOpen = open;
    const curPrefill = prefill;
    if (isOpen && (!wasOpen || (curPrefill && curPrefill !== lastAppliedPrefill))) {
      const openingFresh = !wasOpen;
      wasOpen = true;
      lastAppliedPrefill = curPrefill;
      const hasPrefill = Boolean(
        curPrefill &&
          (curPrefill.addrs ||
            curPrefill.port ||
            curPrefill.pin ||
            curPrefill.name ||
            curPrefill.relay ||
            curPrefill.device_id),
      );
      const targetTab = hasPrefill || initialTab === "dial" ? "dial" : "scan";
      tab = targetTab;
      if (openingFresh) {
        pairedDevice = null;
        dialedTargetOnSubmit = null;
        baselineTrustedIds = untrack(
          () =>
            new Set(
              [...devices.byId.values()]
                .filter((d) => d.trusted && !d.blocked)
                .map((d) => d.id),
            ),
        );
        baselineOnlineIds = untrack(
          () =>
            new Set(
              [...devices.byId.values()]
                .filter((d) => d.online && d.trusted && !d.blocked)
                .map((d) => d.id),
            ),
        );
      }
      if (hasPrefill && curPrefill) {
        dialCandidateTargets = parsePairDialTargets(curPrefill.addrs, curPrefill.port, curPrefill.device_id);
        dialTarget = dialCandidateTargets[0] ?? buildPairDialTarget(curPrefill.addrs, curPrefill.port, curPrefill.device_id);
        dialPin = curPrefill.pin?.trim() ?? "";
        prefillPeerName = curPrefill.name?.trim() ?? "";
        const expectedRelay = curPrefill.relay?.trim() ?? "";
        if (expectedRelay) {
          void verifyPrefillRelay(expectedRelay);
        } else {
          relayMismatchWarning = null;
        }
      } else if (openingFresh) {
        dialCandidateTargets = [];
        dialTarget = "";
        dialPin = "";
        prefillPeerName = "";
        relayMismatchWarning = null;
      }
      if (targetTab === "scan" && link === "live") {
        void ensurePinArmed();
      }
    } else if (!isOpen && wasOpen) {
      wasOpen = false;
      lastAppliedPrefill = null;
      pin = "";
      pinGrant = null;
      pairedDevice = null;
      dialCandidateTargets = [];
      dialTarget = "";
      dialPin = "";
      prefillPeerName = "";
      relayMismatchWarning = null;
      dialedTargetOnSubmit = null;
    }
  });

  $effect(() => {
    if (!open) return;
    const exp = pairing.pairing?.pin_expires_in_secs ?? 0;
    if (pinActive && exp > 0) {
      remainingSecs = exp;
      if (exp > totalWindowSecs) totalWindowSecs = exp;
    } else if (!pinActive && !pin) {
      remainingSecs = 0;
    }
  });

  const countingDown = $derived(open && effectivePinActive && remainingSecs > 0);
  $effect(() => {
    if (!countingDown) return;
    const id = setInterval(() => {
      const next = Math.max(0, remainingSecs - 1);
      remainingSecs = next;
      if (next === 0) {
        pin = "";
        pinGrant = null;
      }
    }, 1000);
    return () => clearInterval(id);
  });

  let wasPinActive = false;
  $effect(() => {
    if (!open) {
      wasPinActive = false;
      return;
    }
    if (wasPinActive && !pinActive) {
      pin = "";
      pinGrant = null;
    }
    wasPinActive = pinActive;
  });

  $effect(() => {
    if (!open || pairedDevice) return;
    for (const d of devices.byId.values()) {
      if (!d.trusted || d.blocked || !d.online) continue;
      const isNewlyTrusted = !baselineTrustedIds.has(d.id);
      const isFreshDialMatch =
        dialedTargetOnSubmit !== null &&
        !baselineOnlineIds.has(d.id) &&
        matchesDialedPeer(d, dialedTargetOnSubmit);
      if (isNewlyTrusted || isFreshDialMatch) {
        pairedDevice = d;
        pushToast(`已成功配对并连接：${deviceDisplayName(d)}`, "success");
        break;
      }
    }
  });

  function close() {
    open = false;
    onclose?.();
  }

  function onKey(e: KeyboardEvent) {
    if (open && e.key === "Escape") {
      e.preventDefault();
      close();
    }
  }

  function handleTabChange(next: string) {
    const t = next === "dial" ? "dial" : "scan";
    tab = t;
    if (t === "scan" && !pin && !pinBusy && link === "live") {
      void ensurePinArmed();
    }
  }

  async function copyPin() {
    if (!pin) return;
    if (await copyToClipboard(pin)) {
      pushToast("PIN 已复制到剪贴板", "success");
      return;
    }
    pinInputEl?.focus();
    pinInputEl?.select();
    pushToast("自动复制失败，已选中 PIN 请按 Ctrl/Cmd+C 手动复制", "warning", 5000);
  }

  async function copyPairUri() {
    const uri = pinGrant?.pair_uri;
    if (!uri) return;
    if (await copyToClipboard(uri)) {
      pushToast("配对链接已复制到剪贴板", "success");
      return;
    }
    pushToast("复制配对链接失败，请手动复制", "warning", 5000);
  }

  function fillDiscovered(d: Device) {
    dialCandidateTargets = [];
    dialTarget = d.addr ?? d.id;
    queueMicrotask(() => dialPinEl?.focus());
  }

  function handleDialTargetInput(raw: string) {
    const parsed = parsePairingUri(raw);
    if (!parsed) return;
    dialCandidateTargets = parsed.targets;
    dialTarget = parsed.primaryTarget || parsed.device_id || "";
    if (parsed.pin) {
      dialPin = parsed.pin;
    }
    if (parsed.name) {
      prefillPeerName = parsed.name;
    }
    if (parsed.relay) {
      void verifyPrefillRelay(parsed.relay);
    } else {
      relayMismatchWarning = null;
    }
    pushToast("已解析配对链接，请核对地址与 PIN 后点击连接", "info");
  }

  async function submitDial() {
    const t = dialTarget.trim();
    if (!t || dialBusy) return;
    dialBusy = true;
    const parsedUri = parsePairingUri(t);
    const effectivePin = dialPin.trim() || parsedUri?.pin || "";
    let candidates: string[];
    if (parsedUri && parsedUri.targets.length > 0) {
      candidates = parsedUri.targets;
      dialCandidateTargets = parsedUri.targets;
      if (parsedUri.name && !prefillPeerName) prefillPeerName = parsedUri.name;
      if (parsedUri.relay) void verifyPrefillRelay(parsedUri.relay);
    } else {
      const manualTargets = parsePairDialTargets(t);
      const baseTargets = manualTargets.length > 0 ? manualTargets : [t];
      candidates =
        baseTargets.length === 1 &&
        dialCandidateTargets.length > 1 &&
        baseTargets[0] === dialCandidateTargets[0]
          ? dialCandidateTargets
          : baseTargets;
    }
    const firstReq = normalizeDialRequest(candidates[0], effectivePin);
    dialedTargetOnSubmit = firstReq.addr ?? firstReq.peer ?? candidates[0];
    let connectedTarget = dialedTargetOnSubmit;
    try {
      const ok = await withToast(async () => {
        let lastError: unknown;
        for (let i = 0; i < candidates.length; i += 1) {
          const candidate = candidates[i];
          const req = normalizeDialRequest(candidate, effectivePin);
          const candidateLabel = req.addr ?? req.peer ?? candidate;
          dialedTargetOnSubmit = candidateLabel;
          try {
            const rep = await api.dial(req);
            connectedTarget = candidateLabel;
            dialTarget = candidate;
            dialPin = "";
            return rep;
          } catch (err) {
            lastError = err;
          }
        }
        throw lastError instanceof Error ? lastError : new Error(String(lastError ?? "配对连接失败"));
      });
      if (ok) {
        pushToast(`已向 ${connectedTarget} 发起配对连接`, "success");
      }
    } finally {
      dialBusy = false;
    }
  }
</script>

<svelte:document onkeydown={onKey} />

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-xs"
    role="dialog"
    aria-modal="true"
    aria-label="客户端内配对新设备"
    data-testid="pairing-modal"
    tabindex="-1"
    onclick={(e) => {
      if (e.target === e.currentTarget) close();
    }}
    onkeydown={(e) => {
      if (e.key === "Escape") close();
    }}
  >
    <div class="w-full max-w-lg rounded-2xl border border-[var(--line)] bg-[var(--card)] shadow-2xl text-[var(--fg)] overflow-hidden">
      <header class="flex items-center justify-between gap-3 border-b border-[var(--line-2)] px-5 py-3.5">
        <div class="flex items-center gap-2.5 min-w-0">
          <span class="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-[var(--accent-soft)] text-[var(--accent)]">
            <Icon name="qr-code" size={16} />
          </span>
          <div class="min-w-0">
            <h2 class="m-0 text-sm font-semibold text-[var(--fg)] truncate">配对新设备</h2>
            <p class="m-0 text-[11px] text-[var(--muted)] truncate">直接在客户端内完成二维码 / PIN 配对</p>
          </div>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          <SegmentedControl
            size="sm"
            value={tab}
            ariaLabel="配对方式"
            onchange={handleTabChange}
            options={[
              { value: "scan", label: "手机扫码", icon: "qr-code" },
              { value: "dial", label: "主动连接", icon: "link" },
            ]}
          />
          <button
            type="button"
            class="icon"
            aria-label="关闭配对窗口"
            onclick={close}
          >
            <Icon name="x" size={14} />
          </button>
        </div>
      </header>

      <div class="max-h-[78vh] overflow-y-auto p-5 flex flex-col gap-3.5">
        {#if pairedDevice}
          <div
            class="rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3.5 flex flex-col gap-2.5"
            role="status"
            data-testid="pairing-modal-success"
          >
            <div class="flex items-start gap-2.5">
              <span class="mt-0.5 shrink-0 text-emerald-600 dark:text-emerald-400">
                <Icon name="check-circle" size={17} />
              </span>
              <div class="min-w-0 flex-1">
                <div class="text-[13px] font-semibold text-[var(--fg)]">
                  已成功配对并连接：{deviceDisplayName(pairedDevice)}
                </div>
                <div class="mt-0.5 text-[11.5px] text-[var(--fg-2)]">
                  {pairedDevice.platform ?? "device"}{pairedDevice.addr ? ` · ${pairedDevice.addr}` : ""}
                </div>
              </div>
            </div>
            <div class="flex flex-wrap justify-end gap-2">
              {#if supportsPhoneMirror(pairedDevice) && onOpenPhoneMirror}
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  onclick={() => {
                    const target = pairedDevice!;
                    close();
                    onOpenPhoneMirror(target);
                  }}
                >
                  <Icon name="smartphone" size={13} />打开手机小窗
                </button>
              {/if}
              {#if onOpenDevice}
                <button
                  type="button"
                  class="btn btn-sm"
                  onclick={() => {
                    const pid = pairedDevice!.id;
                    close();
                    onOpenDevice(pid);
                  }}
                >
                  <Icon name="monitor" size={13} />查看设备
                </button>
              {/if}
              <button type="button" class="btn btn-sm" onclick={close}>完成</button>
            </div>
          </div>
        {/if}

        {#if link !== "live"}
          <AlertBanner
            tone="warning"
            title="本机后台服务未就绪"
            description="待后台服务连接恢复后即可自动生成配对二维码与 PIN。"
          />
        {:else if tab === "scan"}
          <div class="flex items-center justify-between gap-2">
            {#if effectivePinActive}
              <StatusIndicator status="online" label="配对窗口已开启" />
              <span class="mono text-[11.5px] text-[var(--muted)]">剩余 {remainingSecs}s</span>
            {:else if pinBusy}
              <StatusIndicator status="connecting" label="正在生成配对码…" />
            {:else}
              <StatusIndicator status="offline" label="配对窗口未开启" />
            {/if}
          </div>

          {#if effectivePinActive}
            <ProgressBar value={pinPct} label="配对窗口剩余时间" status="streaming" />
          {/if}

          <div class="rounded-xl border border-[var(--line)] bg-[var(--card-2)] p-4 flex flex-col items-center gap-3 text-center">
            {#if pinBusy && !pin}
              <div class="py-8 text-xs text-[var(--muted)]">正在生成配对二维码与 PIN…</div>
            {:else if pin}
              {#if qrSvg && pinGrant?.pair_uri}
                <div class="bg-white p-3 rounded-xl inline-flex shadow-sm" data-testid="pairing-modal-qr">
                  <svg
                    width="188"
                    height="188"
                    viewBox="0 0 {qrSvg.viewBoxSize} {qrSvg.viewBoxSize}"
                    shape-rendering="crispEdges"
                    role="img"
                    aria-label="客户端内扫码配对二维码"
                    class="text-black"
                  >
                    <path d={qrSvg.path} fill="currentColor" />
                  </svg>
                </div>
              {:else if pinGrant?.pair_uri}
                <div class="text-xs text-[var(--muted)]" data-testid="pairing-modal-qr-fallback">
                  配对链接过长，无法生成二维码图形；请点击下方「复制配对链接」分享给对端设备。
                </div>
              {/if}

              <div class="flex items-center justify-center gap-2">
                <div class="pin select-all" data-testid="pairing-modal-pin">{pin}</div>
                <input
                  bind:this={pinInputEl}
                  type="text"
                  readonly
                  value={pin}
                  aria-label="配对弹窗当前 PIN"
                  class="sr-only"
                  tabindex="-1"
                />
                <button type="button" class="icon" aria-label="复制 PIN" title="复制 PIN" onclick={() => void copyPin()}>
                  <Icon name="copy" size={14} />
                </button>
              </div>

              <div class="text-xs text-[var(--fg-2)]">
                打开手机端 Tetherly → 点击「扫码配对」对准上方二维码即可一键配对连接。
              </div>

              {#if qrContainsRelayToken}
                <div class="w-full text-left" data-testid="pairing-modal-relay-token-warning">
                  <AlertBanner
                    tone="warning"
                    title="二维码和配对链接包含共享 relay token"
                    description="仅通过受信任渠道分享。若泄露，请轮换 relay 服务端 token、撤销 PIN 并重新配对；仅撤销 PIN 不会使共享 token 失效。"
                  />
                </div>
              {/if}

              {#if pinGrant?.addrs && pinGrant.addrs.length > 0}
                <div class="flex flex-wrap items-center justify-center gap-1 text-[11px] text-[var(--muted)]">
                  <span>候选地址：</span>
                  {#each pinGrant.addrs as addr (addr)}
                    <span class="badge mono">{addr}{pinGrant.port ? `:${pinGrant.port}` : ""}</span>
                  {/each}
                </div>
              {/if}
              {#if pinGrant?.relay_addr}
                <div class="flex flex-wrap items-center justify-center gap-1 text-[11px] text-[var(--muted)]">
                  <span class="badge badge-accent"><Icon name="globe" size={11} />含盲中继兜底</span>
                  <span class="badge mono">{pinGrant.relay_addr}</span>
                </div>
              {/if}
            {:else}
              <EmptyState compact icon="key" title="配对窗口已关闭" description="点击下方按钮重新生成二维码与 8 位 PIN。" />
            {/if}
          </div>

          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex flex-wrap items-center gap-2">
              <button
                type="button"
                class="btn btn-sm btn-primary"
                disabled={pinBusy}
                onclick={() => void rotatePin()}
              >
                <Icon name="refresh" size={13} />{pin ? "轮换 PIN" : "重新生成"}
              </button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={pinBusy || !pinGrant?.pair_uri}
                onclick={() => void copyPairUri()}
              >
                <Icon name="copy" size={13} />复制配对链接
              </button>
            </div>
            <button
              type="button"
              class="btn btn-sm btn-text btn-danger"
              disabled={pinBusy || !effectivePinActive}
              onclick={() => void revokePin()}
            >
              撤销窗口
            </button>
          </div>
        {:else}
          {#if untrusted.length > 0}
            <div>
              <div class="mb-1.5 text-[11.5px] font-medium text-[var(--fg-2)]">附近待配对设备（{untrusted.length}）</div>
              <div class="list">
                {#each untrusted as d (d.id)}
                  <div class="row compact hov">
                    <span class="ic"><Icon name="monitor" size={14} /></span>
                    <div class="main min-w-0">
                      <div class="name truncate">{d.name}</div>
                      <div class="sub truncate">{d.platform ?? "?"}{d.addr ? ` · ${d.addr}` : ` · ${d.id}`}</div>
                    </div>
                    <button type="button" class="btn btn-sm" onclick={() => fillDiscovered(d)}>填入地址</button>
                  </div>
                {/each}
              </div>
            </div>
          {/if}

          <form
            class="list pad flex flex-col gap-3"
            onsubmit={(e) => {
              e.preventDefault();
              void submitDial();
            }}
          >
            <div class="text-xs text-[var(--muted)]">
              {#if prefillPeerName}
                来自配对链接 <strong class="text-[var(--fg)]">{prefillPeerName}</strong> — 请核对地址与 PIN 后点击「发起配对连接」。
              {:else}
                输入对端局域网 / EasyTier 地址（如 10.126.126.13）、8 位 PIN，或直接粘贴 <span class="mono">tetherly://pair?...</span> 配对链接。
              {/if}
            </div>
            {#if relayMismatchWarning}
              <AlertBanner tone="warning" title="中继配置提示" description={relayMismatchWarning} />
            {/if}
            <div class="flex flex-wrap gap-2">
              <input
                aria-label="弹窗对端地址或设备 ID"
                class="input flex-1 min-w-[180px] mono"
                bind:value={dialTarget}
                oninput={(e) => handleDialTargetInput((e.currentTarget as HTMLInputElement).value)}
                disabled={dialBusy}
                placeholder="IP:45717、设备名或 tetherly://pair 链接"
              />
              <input
                bind:this={dialPinEl}
                aria-label="弹窗配对 PIN 码"
                class="input w-32 mono"
                bind:value={dialPin}
                maxlength={16}
                disabled={dialBusy}
                placeholder="8 位 PIN"
              />
            </div>
            <div class="flex justify-end">
              <button type="submit" class="btn btn-sm btn-primary" disabled={dialBusy || !dialTarget.trim()}>
                <Icon name="link" size={13} />发起配对连接
              </button>
            </div>
          </form>
        {/if}
      </div>
    </div>
  </div>
{/if}
