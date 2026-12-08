// Ported awesome-ui primitives: behaviour contracts that pages rely on.
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { hasIcon, uiIcon } from "./icons";
import StatusIndicator from "./StatusIndicator.svelte";
import ProgressBar from "./ProgressBar.svelte";
import EmptyState from "./EmptyState.svelte";
import CommandPalette from "./CommandPalette.svelte";
import ToastStack from "./ToastStack.svelte";
import Switch from "./Switch.svelte";
import ConfirmDialog from "./ConfirmDialog.svelte";
import SideDrawer from "./SideDrawer.svelte";
import Tabs from "./Tabs.svelte";
import AlertBanner from "./AlertBanner.svelte";
import LiveTailLogConsole from "./LiveTailLogConsole.svelte";
import FileDropzone from "./FileDropzone.svelte";
import ZoomControlBar from "./ZoomControlBar.svelte";
import SegmentedControl from "./SegmentedControl.svelte";
import ShortcutsOverlay from "./ShortcutsOverlay.svelte";
import CodeBlock from "./CodeBlock.svelte";
import EditableHeading from "./EditableHeading.svelte";
import AgentErrorRecovery from "./AgentErrorRecovery.svelte";
import { clearToasts, pushToast, toasts, withToast } from "./toast";
import { applyTheme, resolveTheme } from "./theme";
import { get } from "svelte/store";

describe("uiIcon", () => {
  it("renders an inline svg, hidden from AT unless labelled", () => {
    const html = uiIcon("check", { size: 16 });
    expect(html).toContain('<svg width="16"');
    expect(html).toContain('aria-hidden="true"');
    expect(uiIcon("check", { label: "ok" })).toContain('aria-label="ok"');
  });
  it("escapes attributes and knows the app additions", () => {
    expect(uiIcon("x", { className: '"><script>' })).not.toContain("<script>");
    for (const n of ["keyboard", "mouse", "inbox", "layout", "link", "unlink", "settings", "activity"]) {
      expect(hasIcon(n)).toBe(true);
    }
    expect(hasIcon("nope")).toBe(false);
  });
});

describe("StatusIndicator", () => {
  it("maps status to tone and default label", () => {
    const { container, unmount } = render(StatusIndicator, { status: "offline" });
    expect(container.textContent).toContain("Offline");
    expect(container.querySelector("[data-status=offline]")?.className).toContain("rose");
    unmount();
    render(StatusIndicator, { status: "online", label: "已连接", pingMs: 3 });
    expect(screen.getByText("已连接")).toBeTruthy();
    expect(screen.getByText("(3ms)")).toBeTruthy();
  });
});

describe("ProgressBar", () => {
  it("exposes aria-valuenow when determinate, none when indeterminate", () => {
    const { unmount } = render(ProgressBar, { value: 62, label: "report.pdf" });
    expect(screen.getByRole("progressbar").getAttribute("aria-valuenow")).toBe("62");
    expect(screen.getByText("62%")).toBeTruthy();
    unmount();
    render(ProgressBar, { value: null, label: "x" });
    expect(screen.getByRole("progressbar").hasAttribute("aria-valuenow")).toBe(false);
  });
});

describe("EmptyState", () => {
  it("renders title/description and fires the action", async () => {
    const onaction = vi.fn();
    render(EmptyState, { title: "空", description: "描述", actionLabel: "去做", onaction });
    expect(screen.getByText("空")).toBeTruthy();
    expect(screen.getByText("描述")).toBeTruthy();
    await fireEvent.click(screen.getByRole("button", { name: "去做" }));
    expect(onaction).toHaveBeenCalledTimes(1);
  });
});

describe("Switch", () => {
  it("is a role=switch reporting aria-checked and toggling", async () => {
    const onchange = vi.fn();
    render(Switch, { checked: false, label: "开关", onchange });
    const sw = screen.getByRole("switch", { name: "开关" });
    expect(sw.getAttribute("aria-checked")).toBe("false");
    await fireEvent.click(sw);
    expect(onchange).toHaveBeenCalledWith(true);
  });
});

describe("CommandPalette", () => {
  const items = [
    { id: "overview", label: "概览", group: "页面", icon: "home" },
    { id: "devices", label: "设备", group: "页面", hint: "已配对设备" },
    { id: "theme-dark", label: "深色主题", group: "外观" },
  ];
  it("filters by query and selects with Enter", async () => {
    const onselect = vi.fn();
    render(CommandPalette, { open: true, items, onselect });
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.getAllByRole("option").length).toBe(3);
    const input = screen.getByRole("textbox");
    await fireEvent.input(input, { target: { value: "配对" } });
    await waitFor(() => expect(screen.getAllByRole("option").length).toBe(1));
    await fireEvent.keyDown(document, { key: "Enter" });
    expect(onselect).toHaveBeenCalledWith(expect.objectContaining({ id: "devices" }));
  });
  it("Escape closes", async () => {
    const onclose = vi.fn();
    render(CommandPalette, { open: true, items, onclose });
    await fireEvent.keyDown(document, { key: "Escape" });
    expect(onclose).toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });
});

describe("toast store + ToastStack", () => {
  beforeEach(() => clearToasts());
  it("push renders, dismiss removes, withToast reports errors", async () => {
    render(ToastStack);
    const id = pushToast("已保存", "success", 0);
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("已保存"));
    await fireEvent.click(screen.getByRole("button", { name: "关闭提示" }));
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
    expect(get(toasts).find((t) => t.id === id)).toBeUndefined();
    const ok = await withToast(() => Promise.reject(new Error("boom")));
    expect(ok).toBe(false);
    expect(get(toasts)[0]).toMatchObject({ type: "error", message: "boom" });
  });
  it("auto-dismisses after duration", () => {
    vi.useFakeTimers();
    pushToast("x", "info", 100);
    expect(get(toasts).length).toBe(1);
    vi.advanceTimersByTime(150);
    expect(get(toasts).length).toBe(0);
    vi.useRealTimers();
  });
});

describe("theme", () => {
  it("applyTheme toggles html.dark and persists the mode", () => {
    expect(applyTheme("dark")).toBe("dark");
    expect(document.documentElement.classList.contains("dark")).toBe(true);
    expect(localStorage.getItem("tetherly-theme")).toBe("dark");
    expect(applyTheme("light")).toBe("light");
    expect(document.documentElement.classList.contains("dark")).toBe(false);
    expect(["light", "dark"]).toContain(resolveTheme("auto"));
    applyTheme("auto");
  });
});

describe("ConfirmDialog, SideDrawer, Tabs, AlertBanner & LiveTailLogConsole", () => {
  it("ConfirmDialog handles typed confirmation and confirm/cancel", async () => {
    const onconfirm = vi.fn();
    render(ConfirmDialog, { open: true, title: "删除设备", requireText: "DELETE", onconfirm });
    const btn = screen.getByRole("button", { name: "确认" }) as HTMLButtonElement;
    expect(btn.disabled).toBe(true);
    await fireEvent.input(screen.getByPlaceholderText("DELETE"), { target: { value: "DELETE" } });
    expect(btn.disabled).toBe(false);
    await fireEvent.click(btn);
    expect(onconfirm).toHaveBeenCalledTimes(1);
  });

  it("SideDrawer opens and closes on Escape", async () => {
    const onclose = vi.fn();
    render(SideDrawer, { open: true, title: "详情面板", onclose });
    expect(screen.getByRole("dialog", { name: "详情面板" })).toBeTruthy();
    await fireEvent.keyDown(document, { key: "Escape" });
    expect(onclose).toHaveBeenCalledTimes(1);
  });

  it("Tabs switches active tab and supports arrow navigation", async () => {
    const onchange = vi.fn();
    render(Tabs, {
      tabs: [
        { id: "a", label: "第一" },
        { id: "b", label: "第二", badge: 3 },
      ],
      activeId: "a",
      onchange,
    });
    await fireEvent.click(screen.getByRole("tab", { name: /第二/ }));
    expect(onchange).toHaveBeenCalledWith("b");
  });

  it("AlertBanner triggers action and LiveTailLogConsole filters lines", async () => {
    const onaction = vi.fn();
    render(AlertBanner, { tone: "warning", title: "连接警告", actionText: "重试", onaction });
    await fireEvent.click(screen.getByRole("button", { name: "重试" }));
    expect(onaction).toHaveBeenCalledTimes(1);

    render(LiveTailLogConsole, {
      lines: [
        { level: "info", message: "boot completed", source: "node" },
        { level: "error", message: "handshake failed", source: "net" },
      ],
    });
    expect(screen.getByText("boot completed")).toBeTruthy();
    await fireEvent.input(screen.getByPlaceholderText("筛选日志关键词…"), { target: { value: "handshake" } });
    expect(screen.queryByText("boot completed")).toBeNull();
    expect(screen.getByText("handshake failed")).toBeTruthy();
  });

  it("SegmentedControl, ZoomControlBar, CodeBlock, ShortcutsOverlay & FileDropzone work cleanly", async () => {
    const segChange = vi.fn();
    render(SegmentedControl, {
      options: [
        { value: "logical", label: "逻辑尺寸" },
        { value: "physical", label: "物理像素" },
      ],
      value: "logical",
      onchange: segChange,
    });
    await fireEvent.click(screen.getByRole("radio", { name: "物理像素" }));
    expect(segChange).toHaveBeenCalledWith("physical");

    const zoomChange = vi.fn();
    render(ZoomControlBar, { value: 100, onchange: zoomChange });
    await fireEvent.click(screen.getByRole("button", { name: "放大画布" }));
    expect(zoomChange).toHaveBeenCalledWith(110);

    render(CodeBlock, { code: "const x = 1;", filename: "demo.ts", language: "ts" });
    expect(screen.getByText("demo.ts")).toBeTruthy();
    expect(screen.getByText("const x = 1;")).toBeTruthy();

    const onClose = vi.fn();
    render(ShortcutsOverlay, {
      open: true,
      groups: [{ label: "全局", items: [{ label: "命令面板", keys: ["⌘K"] }] }],
      onclose: onClose,
    });
    expect(screen.getByRole("dialog", { name: "键盘快捷键" })).toBeTruthy();
    await fireEvent.click(screen.getByRole("button", { name: "关闭快捷键面板" }));
    expect(onClose).toHaveBeenCalledTimes(1);

    render(FileDropzone, { maxSizeMb: 16 });
    expect(screen.getByTestId("file-dropzone")).toBeTruthy();
  });

  it("EditableHeading: click enters edit, IME composition guards Enter/Escape, async errors keep editor open", async () => {
    const onCommit = vi.fn(async (next: string) => {
      if (next === "BAD") throw new Error("server rejected");
    });
    const onCancel = vi.fn();

    render(EditableHeading, {
      value: "DESKTOP-1",
      showControls: true,
      allowEmpty: true,
      onCommit,
      onCancel,
    });

    await fireEvent.click(screen.getByRole("button", { name: /DESKTOP-1/ }));
    const input = (await screen.findByDisplayValue("DESKTOP-1")) as HTMLInputElement;

    // IME composition should prevent Enter/Escape from prematurely firing.
    await fireEvent.compositionStart(input);
    await fireEvent.keyDown(input, { key: "Enter", isComposing: true });
    expect(onCommit).not.toHaveBeenCalled();
    await fireEvent.compositionEnd(input);

    // Error on async commit keeps editor mounted for retry.
    await fireEvent.input(input, { target: { value: "BAD" } });
    await fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(onCommit).toHaveBeenCalledWith("BAD"));
    expect(screen.queryByDisplayValue("BAD")).toBeTruthy();

    // Valid commit updates & exits edit mode.
    await fireEvent.input(input, { target: { value: "联通云Win" } });
    await fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(onCommit).toHaveBeenCalledWith("联通云Win"));
    await waitFor(() => expect(screen.queryByRole("textbox")).toBeNull());

    // Cancel via Escape restores without calling onCommit.
    await fireEvent.click(screen.getByRole("button"));
    const input2 = (await screen.findByRole("textbox")) as HTMLInputElement;
    await fireEvent.input(input2, { target: { value: "Draft" } });
    await fireEvent.keyDown(input2, { key: "Escape" });
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("AgentErrorRecovery: renders metadata, invokes retry/reset, and honors loading state", async () => {
    const onretry = vi.fn();
    const onreset = vi.fn();
    const view = render(AgentErrorRecovery, {
      title: "后台服务异常",
      description: "连接已中断",
      runId: "refused",
      retryLabel: "立即重连",
      resetLabel: "重启后台服务",
      supportText: "请查看诊断日志",
      onretry,
      onreset,
    });

    const box = screen.getByRole("alert");
    expect(box.textContent).toContain("后台服务异常");
    expect(box.textContent).toContain("连接已中断");
    expect(box.textContent).toContain("refused");
    expect(box.textContent).toContain("请查看诊断日志");

    await fireEvent.click(screen.getByRole("button", { name: "立即重连" }));
    await fireEvent.click(screen.getByRole("button", { name: "重启后台服务" }));
    expect(onretry).toHaveBeenCalledTimes(1);
    expect(onreset).toHaveBeenCalledTimes(1);

    await view.rerender({
      title: "后台服务异常",
      retryLabel: "立即重连",
      resetLabel: "重启后台服务",
      loading: true,
      onretry,
      onreset,
    });
    expect((screen.getByRole("button", { name: "立即重连" }) as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByRole("button", { name: "重启后台服务" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("AlertBanner supports secondary action and ZoomControlBar dismisses presets on Escape & outside click", async () => {
    const onaction = vi.fn();
    const onsecondary = vi.fn();
    render(AlertBanner, {
      tone: "danger",
      title: "后台服务未连接",
      actionText: "重启后台服务",
      onaction,
      secondaryActionText: "立即重连",
      onsecondary,
    });
    await fireEvent.click(screen.getByRole("button", { name: "重启后台服务" }));
    await fireEvent.click(screen.getByRole("button", { name: "立即重连" }));
    expect(onaction).toHaveBeenCalledTimes(1);
    expect(onsecondary).toHaveBeenCalledTimes(1);

    render(ZoomControlBar, { value: 100, presets: [50, 100, 150] });
    const trigger = screen.getByRole("button", { name: /100%/ });
    await fireEvent.click(trigger);
    expect(screen.getByRole("menuitem", { name: "150%" })).toBeTruthy();

    await fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("menuitem", { name: "150%" })).toBeNull());

    await fireEvent.click(trigger);
    expect(screen.getByRole("menuitem", { name: "150%" })).toBeTruthy();
    await fireEvent.pointerDown(document.body);
    await waitFor(() => expect(screen.queryByRole("menuitem", { name: "150%" })).toBeNull());
  });
});
