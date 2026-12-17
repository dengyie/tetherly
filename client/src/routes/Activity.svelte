<script lang="ts">
  import type { Activity, ActivityCandidate, ClipContent, ClipHistory, ClipStatus, Device, HandoffInbox, MessageHistory, NotifyCandidates } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import { copyToClipboard } from "../lib/pairing";
  import { deviceDisplayName } from "../lib/stores/devices";
  import { bytes, whenMs } from "../lib/fmt";
  import { pushToast, withToast } from "../lib/ui/toast";
  import CodeBlock from "../lib/ui/CodeBlock.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import EmptyState from "../lib/ui/EmptyState.svelte";
  import Tabs from "../lib/ui/Tabs.svelte";

  let {
    data,
    devices = [],
    api = null,
    domainTick = 0,
  }: {
    data: Activity | null;
    devices?: Device[];
    api?: Api | null;
    domainTick?: number;
  } = $props();

  let tab = $state("all");
  const onlinePeers = $derived(devices.filter((d) => d.trusted && !d.blocked && d.online));

  let clipStatus = $state<ClipStatus | null>(null);
  let clipContent = $state<ClipContent | null>(null);
  let clipHistory = $state<ClipHistory | null>(null);
  let msgHistory = $state<MessageHistory | null>(null);
  let handoffInbox = $state<HandoffInbox | null>(null);
  let notifyCandidates = $state<NotifyCandidates | null>(null);

  let clipText = $state("");
  let targetPeer = $state("");
  let msgText = $state("");
  let handoffUrl = $state("");
  let handoffTitle = $state("");
  let replyOpenId = $state<string | null>(null);
  let replyDrafts = $state<Record<string, string>>({});
  let busy = $state(false);
  let localActivityOverride = $state<Activity | null>(null);
  let lastDataProp: Activity | null = null;
  $effect(() => {
    if (data !== lastDataProp) {
      lastDataProp = data;
      localActivityOverride = null;
    }
  });
  const effectiveData = $derived(localActivityOverride ?? data);

  $effect(() => {
    if (targetPeer && !onlinePeers.some((d) => d.id === targetPeer)) {
      targetPeer = onlinePeers[0]?.id ?? "";
    } else if (!targetPeer && onlinePeers.length > 0) {
      targetPeer = onlinePeers[0].id;
    }
  });

  const activeCandidates = $derived(notifyCandidates?.candidates ?? effectiveData?.candidates ?? []);
  const latestOtpCandidate = $derived.by(() => {
    const otps = activeCandidates.filter((c) => c.has_otp);
    otps.sort((a, b) => (b.created_ms ?? 0) - (a.created_ms ?? 0));
    return otps[0] ?? null;
  });

  let disposed = false;
  let secondaryBusy = false;
  let secondaryQueued = false;
  let dirtyWhileHidden = false;
  let secondaryTimer: ReturnType<typeof setTimeout> | null = null;

  async function refreshSecondary() {
    if (disposed || !api || tab === "all") return;
    if (secondaryBusy) {
      secondaryQueued = true;
      return;
    }
    secondaryBusy = true;
    try {
      if (tab === "clipboard") {
        const [cs, cc, ch] = await Promise.all([
          api.clipStatus().catch(() => null),
          api.clip().catch(() => null),
          api.clipHistory().catch(() => null),
        ]);
        if (disposed) return;
        if (cs) clipStatus = cs;
        if (cc) clipContent = cc;
        if (ch) clipHistory = ch;
      } else if (tab === "comms") {
        const [mh, hi] = await Promise.all([api.messages().catch(() => null), api.handoffInbox("pending").catch(() => null)]);
        if (disposed) return;
        if (mh) msgHistory = mh;
        if (hi) handoffInbox = hi;
      } else if (tab === "notify") {
        const nc = await api.notifyCandidates().catch(() => null);
        if (disposed) return;
        if (nc) notifyCandidates = nc;
      }
    } finally {
      secondaryBusy = false;
      if (!disposed && secondaryQueued) {
        secondaryQueued = false;
        scheduleSecondary();
      }
    }
  }

  function scheduleSecondary() {
    if (disposed || !api || tab === "all") return;
    if (typeof document !== "undefined" && document.hidden) {
      dirtyWhileHidden = true;
      return;
    }
    if (secondaryTimer) clearTimeout(secondaryTimer);
    secondaryTimer = setTimeout(() => {
      secondaryTimer = null;
      if (!disposed) void refreshSecondary();
    }, 250);
  }

  $effect(() => {
    void tab;
    void domainTick;
    scheduleSecondary();
  });

  $effect(() => {
    const onVis = () => {
      if (typeof document !== "undefined" && !document.hidden && dirtyWhileHidden) {
        dirtyWhileHidden = false;
        scheduleSecondary();
      }
    };
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVis);
    }
    return () => {
      disposed = true;
      secondaryQueued = false;
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVis);
      }
      if (secondaryTimer) {
        clearTimeout(secondaryTimer);
        secondaryTimer = null;
      }
    };
  });

  async function syncClip(customText?: string) {
    if (!api) return;
    busy = true;
    await withToast(async () => {
      await api.syncClip({ text: customText || undefined, peer: targetPeer || undefined });
      if (customText) clipText = "";
      await refreshSecondary();
    }, "剪贴板同步已发送");
    busy = false;
  }

  async function sendMsg() {
    if (!api || !msgText.trim()) return;
    busy = true;
    await withToast(async () => {
      await api.sendMessage({ text: msgText.trim(), peer: targetPeer || undefined });
      msgText = "";
      await refreshSecondary();
    }, "消息已发送");
    busy = false;
  }

  async function sendHandoff() {
    if (!api || !handoffUrl.trim()) return;
    busy = true;
    await withToast(async () => {
      await api.sendHandoff({ url: handoffUrl.trim(), title: handoffTitle.trim() || undefined, peer: targetPeer || undefined });
      handoffUrl = "";
      handoffTitle = "";
      await refreshSecondary();
    }, "接力链接已投递");
    busy = false;
  }

  async function copyOtp() {
    if (!api || !latestOtpCandidate) return;
    busy = true;
    await withToast(() => api.copyLatestOtp(latestOtpCandidate.id), "已复制最新验证码");
    busy = false;
  }

  async function openCandidate(id: string) {
    if (!api) return;
    busy = true;
    await withToast(async () => {
      await api.openNotify({ id });
      await refreshSecondary();
    }, "已触发打开通知链接");
    busy = false;
  }

  async function submitCandidateReply(id: string) {
    if (!api) return;
    const text = (replyDrafts[id] ?? "").trim();
    if (!text) return;
    busy = true;
    await withToast(async () => {
      await api.sendReply({ id, text });
      replyDrafts = { ...replyDrafts, [id]: "" };
      if (replyOpenId === id) replyOpenId = null;
      await refreshSecondary();
    }, "快速回复已发送");
    busy = false;
  }

  async function takeReplyItem(id: string) {
    if (!api) return;
    busy = true;
    try {
      const rep = await api.takeReply({ id });
      const copied = rep?.text ? await copyToClipboard(rep.text) : false;
      pushToast(copied ? "已取回并复制回复内容" : "已取回回复内容", "success");
      await refreshSecondary();
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 5000);
    } finally {
      busy = false;
    }
  }

  function copyLocalText(text: string, msg = "已复制到剪贴板") {
    void copyToClipboard(text).then((ok) => {
      pushToast(ok ? msg : "复制到剪贴板失败", ok ? "success" : "warning");
    });
  }

  async function handleHandoffAction(id: string, open: boolean) {
    if (!api || busy) return;
    busy = true;
    try {
      await withToast(
        async () => {
          if (open) {
            await api.openHandoff({ id });
          } else {
            await api.dismissHandoff({ id });
          }
          const [hi, act] = await Promise.all([
            api.handoffInbox("pending").catch(() => null),
            api.activity().catch(() => null),
          ]);
          if (disposed) return;
          if (hi) handoffInbox = hi;
          if (act && Array.isArray(act.handoffs)) {
            localActivityOverride = act;
          } else if (effectiveData) {
            localActivityOverride = {
              ...effectiveData,
              handoffs: effectiveData.handoffs.map((h) =>
                h.id === id ? { ...h, status: open ? "opened" : "dismissed" } : h,
              ),
            };
          }
        },
        open ? "已打开接力链接" : "已忽略接力链接",
      );
    } finally {
      busy = false;
    }
  }

  const statusLabel: Record<string, string> = {
    pending: "待处理",
    opened: "已打开",
    dismissed: "已忽略",
    rejected: "已拒绝",
  };
  const statusTone: Record<string, string> = { pending: "badge-warn", opened: "badge-ok", rejected: "badge-err" };

  const tabs = $derived([
    { id: "all", label: "全部动态", icon: "activity" },
    { id: "clipboard", label: "剪贴板同步", icon: "clipboard" },
    { id: "comms", label: "消息与接力", icon: "message", badge: (effectiveData?.messages.length ?? 0) + (effectiveData?.handoffs.length ?? 0) || undefined },
    { id: "notify", label: "通知与验证码", icon: "bell", badge: effectiveData?.candidates.length || undefined },
  ]);
</script>

<PageHeader subtitle="跨设备剪贴板、直连消息、接力投递与通知中心" />

<Tabs
  bind:activeId={tab}
  {tabs}
  ariaLabel="动态分类"
/>

{#snippet candidateRow(c: ActivityCandidate)}
  <div class="row hov flex-wrap" data-testid="notify-candidate-row">
    <span class="ic"><Icon name="bell" size={15} /></span>
    <div class="main min-w-0">
      <div class="flex items-center gap-2">
        <span class="name">{c.app_name || c.app_id}</span>
        {#if c.has_otp}<span class="badge badge-accent"><Icon name="key" size={10} />含验证码</span>{/if}
      </div>
      <div class="text-[12.5px]">{c.title}</div>
      <div class="sub">来自 {c.source} · {whenMs(c.expires_ms)} 过期</div>
    </div>
    {#if api}
      <div class="acts shrink-0 flex-wrap">
        {#if c.actions?.includes("open")}
          <button type="button" class="btn btn-sm" disabled={busy} onclick={() => void openCandidate(c.id)}>打开</button>
        {/if}
        {#if c.actions?.includes("reply")}
          <button
            type="button"
            class="btn btn-sm {replyOpenId === c.id ? 'btn-primary' : ''}"
            disabled={busy}
            onclick={() => {
              replyOpenId = replyOpenId === c.id ? null : c.id;
            }}
          >快速回复</button>
        {/if}
        <button type="button" class="btn btn-sm" disabled={busy} onclick={() => void withToast(() => api!.copyNotify({ id: c.id }), "已复制")}>复制</button>
        <button type="button" class="btn btn-sm btn-text" disabled={busy} onclick={() => void withToast(() => api!.dismissNotify({ id: c.id })).then(refreshSecondary)}>忽略</button>
      </div>
    {/if}
    {#if api && replyOpenId === c.id && c.actions?.includes("reply")}
      <form
        class="mt-2 flex w-full items-center gap-2 border-t border-[var(--line-2)] pt-2"
        data-testid="candidate-reply-composer"
        onsubmit={(e) => {
          e.preventDefault();
          void submitCandidateReply(c.id);
        }}
      >
        <input
          class="input flex-1 min-w-0"
          aria-label="快速回复内容"
          placeholder="输入回复内容并发送回对端应用…"
          value={replyDrafts[c.id] ?? ""}
          oninput={(e) => {
            replyDrafts = { ...replyDrafts, [c.id]: (e.currentTarget as HTMLInputElement).value };
          }}
        />
        <button type="submit" class="btn btn-sm btn-primary" disabled={busy || !(replyDrafts[c.id] ?? "").trim()}>发送回复</button>
        <button type="button" class="btn btn-sm btn-ghost" onclick={() => (replyOpenId = null)}>取消</button>
      </form>
    {/if}
  </div>
{/snippet}

{#if tab === "all"}
  <div class="grid gap-x-4 lg:grid-cols-2">
    <div>
      <div class="list-title">通知候选 <span class="acts dim">{data?.candidates.length ?? 0}</span></div>
      <div class="list">
        {#if (data?.candidates.length ?? 0) === 0}
          <EmptyState compact icon="bell" title="暂无通知候选" />
        {:else}
          {#each data?.candidates ?? [] as c (c.id)}
            {@render candidateRow(c)}
          {/each}
        {/if}
      </div>
    </div>

    <div>
      <div class="list-title">待取回复 <span class="acts dim">{data?.replies.length ?? 0}</span></div>
      <div class="list">
        {#if (data?.replies.length ?? 0) === 0}
          <EmptyState compact icon="message" title="没有等待取回的快速回复" />
        {:else}
          {#each data?.replies ?? [] as r (r.id)}
            <div class="row hov" data-testid="pending-reply-row">
              <span class="ic"><Icon name="message" size={15} /></span>
              <div class="main">
                <div class="name">{r.app_id}</div>
                <div class="sub">来自 {r.source}</div>
              </div>
              {#if api}
                <div class="acts shrink-0">
                  <button
                    type="button"
                    class="btn btn-sm btn-primary"
                    data-testid="reply-take-btn"
                    disabled={busy}
                    onclick={() => void takeReplyItem(r.id)}
                  >
                    取回/复制
                  </button>
                </div>
              {/if}
            </div>
          {/each}
        {/if}
      </div>
    </div>

    <div>
      <div class="list-title">直连消息 <span class="acts dim">{effectiveData?.messages.length ?? 0}</span></div>
      <div class="list">
        {#if (effectiveData?.messages.length ?? 0) === 0}
          <EmptyState compact icon="send" title="暂无消息记录" />
        {:else}
          {#each effectiveData?.messages ?? [] as m (m.id)}
            <div class="row hov">
              <span class="badge shrink-0">{m.direction === "inbound" ? "收" : "发"}</span>
              <div class="main">
                <div class="break-words text-[12.5px]">{m.text}</div>
                <div class="sub">{m.peer} · {whenMs(m.timestamp_ms)}</div>
              </div>
              {#if !m.read}<span class="dot" data-state="connecting" title="未读"></span>{/if}
            </div>
          {/each}
        {/if}
      </div>
    </div>

    <div>
      <div class="list-title">资源投递 <span class="acts dim">{effectiveData?.handoffs.length ?? 0}</span></div>
      <div class="list">
        {#if (effectiveData?.handoffs.length ?? 0) === 0}
          <EmptyState compact icon="external-link" title="暂无来自其他设备的链接投递" />
        {:else}
          {#each effectiveData?.handoffs ?? [] as h (h.id)}
            <div class="row hov flex-wrap" data-testid="handoff-row">
              <span class="ic"><Icon name="external-link" size={15} /></span>
              <div class="main min-w-0">
                <div class="flex items-center gap-2">
                  <span class="name truncate">{h.title || h.url}</span>
                  <span class="badge {statusTone[h.status] ?? ''}">{statusLabel[h.status] ?? h.status}</span>
                </div>
                <div class="sub truncate">{h.sender_alias || h.sender_id} · {h.url} · {whenMs(h.received_ms)}</div>
              </div>
              <div class="acts flex items-center gap-1.5">
                {#if api && h.status === "pending"}
                  <button type="button" class="btn btn-sm btn-primary" data-testid="handoff-open-btn" disabled={busy} onclick={() => void handleHandoffAction(h.id, true)}>打开</button>
                  <button type="button" class="btn btn-sm btn-text" data-testid="handoff-dismiss-btn" disabled={busy} onclick={() => void handleHandoffAction(h.id, false)}>忽略</button>
                {/if}
                <button type="button" class="btn btn-sm" data-testid="handoff-copy-btn" onclick={() => copyLocalText(h.url, "接力链接已复制")}>复制链接</button>
              </div>
            </div>
          {/each}
        {/if}
      </div>
    </div>
  </div>
{:else if tab === "clipboard"}
  <div class="list-title">
    剪贴板同步
    {#if clipStatus}
      <span class="acts dim">入站 {clipStatus.inbound_count} · 出站 {clipStatus.outbound_count} · {bytes(clipStatus.bytes)}</span>
    {/if}
  </div>
  <div class="list">
    <form class="row flex-wrap gap-2" onsubmit={(e) => { e.preventDefault(); void syncClip(clipText.trim()); }}>
      <select class="field" bind:value={targetPeer} aria-label="目标设备">
        <option value="">自动选择对端</option>
        {#each onlinePeers as d (d.id)}
          <option value={d.id}>{deviceDisplayName(d)}</option>
        {/each}
      </select>
      <input class="input flex-1 min-w-[200px]" bind:value={clipText} placeholder="输入自定义文本推送到对端，或留空同步系统剪贴板" />
      <button type="submit" class="btn btn-sm btn-primary" disabled={!api || busy}><Icon name="clipboard" size={12} />推送同步</button>
    </form>
  </div>

  {#if clipContent?.has_text && clipContent.text}
    <div class="list-title">
      当前剪贴板文本
      <span class="acts flex items-center gap-1.5">
        <button type="button" class="btn btn-sm" onclick={() => copyLocalText(clipContent!.text!)}>复制当前内容</button>
        {#if api}
          <button type="button" class="btn btn-sm btn-text" onclick={() => void withToast(() => api!.clearClip(), "已清空剪贴板历史").then(refreshSecondary)}>清空</button>
        {/if}
      </span>
    </div>
    <CodeBlock filename="clipboard.txt" code={clipContent.text} maxHeight="180px" />
  {/if}

  <div class="list-title">历史记录 <span class="acts dim">{clipHistory?.total ?? 0}</span></div>
  <div class="list">
    {#if !clipHistory?.entries?.length}
      <EmptyState compact icon="clipboard" title="暂无剪贴板历史" />
    {:else}
      {#each clipHistory.entries as entry (entry.seq)}
        <div class="row hov">
          <span class="badge shrink-0">{entry.direction === "inbound" ? "收" : "发"}</span>
          <div class="main">
            <div class="break-words text-[12.5px]">{entry.source || "系统剪贴板"}</div>
            <div class="sub mono">{bytes(entry.bytes)} · #{entry.hash.slice(0, 12)} · {whenMs(entry.timestamp_ms)}</div>
          </div>
          <button type="button" class="btn btn-sm" onclick={() => copyLocalText(entry.hash)}>复制摘要</button>
        </div>
      {/each}
    {/if}
  </div>
{:else if tab === "comms"}
  <div class="grid gap-4 lg:grid-cols-2">
    <div>
      <div class="list-title">发送直连消息</div>
      <div class="list">
        <form class="row flex-wrap gap-2" onsubmit={(e) => { e.preventDefault(); void sendMsg(); }}>
          <select class="field" bind:value={targetPeer} aria-label="消息目标设备">
            <option value="">默认在线设备</option>
            {#each onlinePeers as d (d.id)}
              <option value={d.id}>{d.alias || d.name}</option>
            {/each}
          </select>
          <input class="input flex-1 min-w-[160px]" bind:value={msgText} placeholder="输入要发送的消息文本…" />
          <button type="submit" class="btn btn-sm btn-primary" disabled={!api || busy || !msgText.trim()}>发送</button>
        </form>
      </div>
      <div class="list-title">
        消息记录
        <span class="acts flex items-center gap-2 dim">
          <span>{msgHistory?.total ?? effectiveData?.messages.length ?? 0}</span>
          {#if api && (msgHistory?.messages.length || effectiveData?.messages.length)}
            <button type="button" class="btn btn-sm btn-text" onclick={() => void withToast(() => api!.clearMessages(), "消息记录已清空").then(refreshSecondary)}>清空</button>
          {/if}
        </span>
      </div>
      <div class="list">
        {#each msgHistory?.messages ?? effectiveData?.messages ?? [] as m (m.id)}
          <div class="row compact hov">
            <span class="badge shrink-0">{m.direction === "inbound" ? "收" : "发"}</span>
            <div class="main">
              <div class="break-words text-[12.5px]">{m.text}</div>
              <div class="sub">{m.peer} · {whenMs(m.timestamp_ms)}</div>
            </div>
          </div>
        {:else}
          <EmptyState compact icon="message" title="暂无消息" />
        {/each}
      </div>
    </div>

    <div>
      <div class="list-title">发送 URL / 接力任务</div>
      <div class="list">
        <form class="row flex-wrap gap-2" onsubmit={(e) => { e.preventDefault(); void sendHandoff(); }}>
          <input class="input flex-1 min-w-[180px]" bind:value={handoffUrl} placeholder="https://..." />
          <input class="input w-36" bind:value={handoffTitle} placeholder="标题（可选）" />
          <button type="submit" class="btn btn-sm btn-primary" disabled={!api || busy || !handoffUrl.trim()}>投递</button>
        </form>
      </div>
      <div class="list-title">
        待处理接力收件箱
        <span class="acts flex items-center gap-2 dim">
          <span>{handoffInbox?.count ?? effectiveData?.handoffs.filter((h) => h.status === "pending").length ?? 0}</span>
          {#if api && (handoffInbox?.entries.length || effectiveData?.handoffs.length)}
            <button
              type="button"
              class="btn btn-sm btn-text"
              onclick={() =>
                void withToast(() => api!.clearHandoffInbox(), "接力收件箱已清空").then(async () => {
                  await refreshSecondary();
                  const act = await api!.activity().catch(() => null);
                  if (act && Array.isArray(act.handoffs)) localActivityOverride = act;
                })}
            >清空</button>
          {/if}
        </span>
      </div>
      <div class="list">
        {#if handoffInbox}
          {#each handoffInbox.entries as h (h.id)}
            <div class="row hov flex-wrap">
              <div class="main min-w-0">
                <div class="name truncate">{h.title || h.url}</div>
                <div class="sub truncate">{h.from_alias || h.from_peer} · {h.url} · {whenMs(h.received_at_ms)}</div>
              </div>
              {#if api}
                <div class="acts flex items-center gap-1.5">
                  <button type="button" class="btn btn-sm btn-primary" disabled={busy} onclick={() => void handleHandoffAction(h.id, true)}>打开</button>
                  <button type="button" class="btn btn-sm" onclick={() => copyLocalText(h.url, "接力链接已复制")}>复制链接</button>
                  <button type="button" class="btn btn-sm btn-text" disabled={busy} onclick={() => void handleHandoffAction(h.id, false)}>忽略</button>
                </div>
              {/if}
            </div>
          {:else}
            <EmptyState compact icon="external-link" title="暂无待处理接力" />
          {/each}
        {:else}
          {#each (effectiveData?.handoffs ?? []).filter((h) => h.status === "pending") as h (h.id)}
            <div class="row hov flex-wrap">
              <div class="main min-w-0">
                <div class="name truncate">{h.title || h.url}</div>
                <div class="sub truncate">{h.sender_alias || h.sender_id} · {h.url} · {whenMs(h.received_ms)}</div>
              </div>
              {#if api}
                <div class="acts flex items-center gap-1.5">
                  <button type="button" class="btn btn-sm btn-primary" disabled={busy} onclick={() => void handleHandoffAction(h.id, true)}>打开</button>
                  <button type="button" class="btn btn-sm" onclick={() => copyLocalText(h.url, "接力链接已复制")}>复制链接</button>
                  <button type="button" class="btn btn-sm btn-text" disabled={busy} onclick={() => void handleHandoffAction(h.id, false)}>忽略</button>
                </div>
              {/if}
            </div>
          {:else}
            <EmptyState compact icon="external-link" title="暂无待处理接力" />
          {/each}
        {/if}
      </div>
    </div>
  </div>
{:else if tab === "notify"}
  <div class="list-title">
    通知与验证码候选
    {#if api}
      <span class="acts">
        <button
          type="button"
          class="btn btn-sm btn-primary"
          disabled={busy || !latestOtpCandidate}
          title={!latestOtpCandidate ? "当前暂无含验证码的通知候选" : "复制最新收到的验证码"}
          onclick={() => void copyOtp()}
        >
          <Icon name="key" size={12} />一键复制最新验证码
        </button>
      </span>
    {/if}
  </div>
  <div class="list">
    {#each activeCandidates as c (c.id)}
      {@render candidateRow(c)}
    {:else}
      <EmptyState compact icon="bell" title="暂无通知候选" />
    {/each}
  </div>
{/if}
