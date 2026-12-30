import { Scroll, signal, Text, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import {
  describeLinkPath,
  formatDeviceName,
  getModeMeta,
  getSlotStateMeta,
} from "../lib/format";
import type { AppStore } from "../lib/store";
import { Badge } from "../ui/Badge";
import { Banner } from "../ui/Banner";
import { ActionButton } from "../ui/Button";
import { Card } from "../ui/Card";
import { Field } from "../ui/Field";
import { Icon, type IconName } from "../ui/Icon";
import { SwitchControl } from "../ui/SwitchControl";

function StatCard(props: {
  title: string;
  value: string;
  detail: string;
  icon: IconName;
  tone?: "primary" | "success" | "warning" | "muted-foreground";
  onPress: () => void;
  testID?: string;
}) {
  return (
    <BaseButton
      testID={props.testID}
      onPress={props.onPress}
      class="flex-1 rounded-xl border border-border bg-card p-4 gap-2 hover:bg-secondary/60 active:bg-secondary transition-colors"
    >
      <View class="flex-row items-center justify-between">
        <Text class="text-xs font-medium text-muted-foreground">{props.title}</Text>
        <Icon name={props.icon} size={15} color={props.tone ?? "muted-foreground"} />
      </View>
      <Text class="text-2xl font-bold tracking-tight text-card-foreground">{props.value}</Text>
      <Text class="truncate text-xs text-muted-foreground">{props.detail}</Text>
    </BaseButton>
  );
}

export function OverviewView(props: { store: AppStore }) {
  const s = props.store;
  const showAdvanced = signal(false);

  const nodeBadge = () => {
    switch (s.nodeState()) {
      case "online":
        return { label: "Online", tone: "success" as const };
      case "needs_login":
        return { label: "Needs Login", tone: "warning" as const };
      case "starting":
        return { label: "Starting", tone: "info" as const };
      default:
        return { label: "Offline", tone: "neutral" as const };
    }
  };

  const selfNode = () => s.meshStatus()?.self_node ?? null;
  const primaryIp = () => selfNode()?.tailnet_ips?.[0] ?? null;

  const isRunning = () => {
    const st = s.nodeState();
    return st === "online" || st === "needs_login" || st === "starting";
  };

  const derpOnlyWarning = () => {
    const h = s.linkHealthSummary();
    return h.kind === "derp" || (h.derpCount > 0 && s.attachments().some((a) => Boolean(a.link_warning)));
  };

  return (
    <Scroll class="flex-1" contentClass="p-6 gap-5">
      {/* Node Status & Connection Hero Card */}
      <Card
        title="Tailnet Node & Connection"
        subtitle="Runs an embedded userspace tsnet node — zero conflicts with system Tailscale"
        right={
          <View class="flex-row items-center gap-2">
            <Badge label={nodeBadge().label} tone={nodeBadge().tone} dot />
            <If when={primaryIp()}>
              {(ip) => (
                <ActionButton
                  label={ip()}
                  icon="copy"
                  variant="outline"
                  size="sm"
                  onPress={() => void s.copyText(ip(), `Copied Tailnet IP ${ip()}`)}
                />
              )}
            </If>
          </View>
        }
      >
        {/* Live Identity Summary Row */}
        <View class="flex-row gap-3 rounded-lg border border-border bg-surface-subtle p-3">
          <View class="flex-1 gap-0.5">
            <Text class="text-[11px] font-medium text-muted-foreground">Hostname</Text>
            <Text class="font-mono text-sm font-semibold text-foreground">
              {selfNode()?.hostname || s.config().hostname || "auto-generated"}
            </Text>
          </View>
          <View class="flex-1 gap-0.5">
            <Text class="text-[11px] font-medium text-muted-foreground">Tailnet IP</Text>
            <Text class="font-mono text-sm font-semibold text-foreground">
              {primaryIp() ?? "—"}
            </Text>
          </View>
          <View class="flex-1 gap-0.5">
            <Text class="text-[11px] font-medium text-muted-foreground">Control Server</Text>
            <Text class="truncate text-sm font-medium text-foreground">
              {s.config().controlMode === "headscale" && s.config().controlUrl.trim()
                ? s.config().controlUrl.trim()
                : "Tailscale Official"}
            </Text>
          </View>
          <View class="flex-1 gap-0.5">
            <Text class="text-[11px] font-medium text-muted-foreground">Link Quality</Text>
            <Text class="text-sm font-medium text-foreground">
              {s.linkHealthSummary().kind === "direct"
                ? `Direct P2P (${s.linkHealthSummary().directCount})`
                : s.linkHealthSummary().kind === "derp"
                  ? `DERP Relay (${s.linkHealthSummary().derpCount})`
                  : s.nodeState() === "online"
                    ? "Mesh Connected"
                    : "Disconnected"}
            </Text>
          </View>
        </View>

        {/* Control Server Switcher & Node Configuration */}
        <View class="gap-3 pt-1">
          <View class="flex-row items-center justify-between gap-3">
            <Text class="text-xs font-medium text-foreground">Coordination Server</Text>
            <View class="flex-row gap-1 rounded-lg bg-secondary p-1">
              <BaseButton
                testID="control-tailscale-btn"
                selected={s.config().controlMode === "tailscale"}
                onPress={() => s.updateConfig({ controlMode: "tailscale" })}
                class="rounded-md px-3 py-1 hover:bg-accent selected:bg-card selected:border selected:border-border transition-colors"
              >
                <Text
                  class={`text-xs ${s.config().controlMode === "tailscale" ? "font-semibold text-foreground" : "text-muted-foreground"}`}
                >
                  Tailscale Cloud
                </Text>
              </BaseButton>
              <BaseButton
                testID="control-headscale-btn"
                selected={s.config().controlMode === "headscale"}
                onPress={() => s.updateConfig({ controlMode: "headscale" })}
                class="rounded-md px-3 py-1 hover:bg-accent selected:bg-card selected:border selected:border-border transition-colors"
              >
                <Text
                  class={`text-xs ${s.config().controlMode === "headscale" ? "font-semibold text-foreground" : "text-muted-foreground"}`}
                >
                  Self-Hosted Headscale
                </Text>
              </BaseButton>
            </View>
          </View>

          <View class="flex-row gap-3">
            <View class="flex-1">
              <Field
                testID="input-hostname"
                label="Node Hostname"
                value={s.config().hostname}
                placeholder="e.g. lab-host-a"
                mono
                disabled={isRunning() && !s.demoMode()}
                onChange={(v) => s.updateConfig({ hostname: v })}
              />
            </View>
            <If when={s.config().controlMode === "headscale"}>
              <View class="flex-1">
                <Field
                  testID="input-control-url"
                  label="Headscale Control URL"
                  value={s.config().controlUrl}
                  placeholder="https://hs.example.com"
                  mono
                  disabled={isRunning() && !s.demoMode()}
                  onChange={(v) => s.updateConfig({ controlUrl: v })}
                />
              </View>
            </If>
          </View>

          <View class="flex-row items-center justify-between pt-1">
            <ActionButton
              label={showAdvanced() ? "Hide Advanced Options" : "Auth Key & CLI Path"}
              icon="settings"
              variant="ghost"
              size="sm"
              onPress={() => showAdvanced.update((v) => !v)}
            />
            <View class="flex-row items-center gap-2">
              <If
                when={isRunning()}
                else={
                  <ActionButton
                    testID="overview-start-btn"
                    label="Start TailCable Node"
                    icon="play"
                    variant="primary"
                    busy={s.busyAction() === "start"}
                    onPress={() => void s.startNode()}
                  />
                }
              >
                <ActionButton
                  testID="overview-stop-btn"
                  label="Stop Node"
                  icon="square"
                  variant="danger"
                  busy={s.busyAction() === "stop"}
                  onPress={() => void s.stopNode()}
                />
              </If>
            </View>
          </View>

          <If when={showAdvanced()}>
            <View class="gap-3 rounded-xl border border-border bg-surface-subtle p-3.5">
              <View class="flex-row gap-3">
                <View class="flex-1">
                  <Field
                    testID="input-auth-key"
                    label="Pre-Auth Key (optional)"
                    value={s.config().authKey}
                    placeholder="tskey-auth-..."
                    helper="Used only when starting `tailcable up`; never persisted to disk."
                    masked
                    mono
                    onChange={(v) => s.updateConfig({ authKey: v })}
                  />
                </View>
                <View class="flex-1">
                  <Field
                    testID="input-cli-path"
                    label="Custom CLI Binary Path (optional)"
                    value={s.config().cliPath}
                    placeholder="Auto (bundled / PATH)"
                    helper={
                      s.resolvedBinary()
                        ? `Active binary: ${s.resolvedBinary()}`
                        : "Leave blank to use bundled binary or system PATH."
                    }
                    mono
                    onChange={(v) => s.updateConfig({ cliPath: v })}
                  />
                </View>
              </View>
              <View class="flex-row gap-6 pt-1">
                <View class="flex-1">
                  <SwitchControl
                    label="Ephemeral Node"
                    description="Auto-remove from Tailnet when offline"
                    checked={s.config().ephemeral}
                    onChange={(checked) => s.updateConfig({ ephemeral: checked })}
                  />
                </View>
                <View class="flex-1">
                  <SwitchControl
                    label="Host-Only Mode (--no-vhci)"
                    description="Skip client virtual USB driver initialization"
                    checked={s.config().noVhci}
                    onChange={(checked) => s.updateConfig({ noVhci: checked })}
                  />
                </View>
              </View>
            </View>
          </If>
        </View>
      </Card>

      {/* DERP Health Warning if active */}
      <If when={derpOnlyWarning()}>
        <Banner
          tone="warning"
          title="DERP Relay Path Detected"
          message="One or more remote peers are relaying traffic through DERP instead of Direct P2P UDP. Bootloader, Fastboot, and EDL flashing may be slow or time out — inspect peer paths in Remote USB before flashing."
          actions={
            <ActionButton
              label="Inspect Peers"
              variant="outline"
              size="sm"
              onPress={() => s.activeTab.set("remote")}
            />
          }
        />
      </If>

      {/* 3 Clean Summary Metric Cards */}
      <View class="flex-row gap-4">
        <StatCard
          testID="stat-local"
          title="Local USB (Host A)"
          value={`${s.sharedSlots().length} / ${s.localDevices().length}`}
          detail={
            s.sharedSlots().length > 0
              ? `${s.sharedSlots().length} physical port(s) locked & shared`
              : `${s.localDevices().length} physical USB device(s) detected`
          }
          icon="usb"
          tone="primary"
          onPress={() => s.activeTab.set("local")}
        />
        <StatCard
          testID="stat-remote"
          title="Remote Attached (Client B)"
          value={String(s.attachments().length)}
          detail={
            s.attachments().some((a) => a.state === "reenumerating")
              ? "Sticky auto-reattach tracking mode switch..."
              : s.attachments().length > 0
                ? "Active sticky USB/IP bridges running"
                : "No remote USB slots attached"
          }
          icon="link"
          tone={s.attachments().length > 0 ? "success" : "muted-foreground"}
          onPress={() => s.activeTab.set("remote")}
        />
        <StatCard
          testID="stat-peers"
          title="Tailnet Peers"
          value={`${s.linkHealthSummary().onlinePeers} / ${s.peers().length}`}
          detail={
            s.linkHealthSummary().onlinePeers > 0
              ? `${s.linkHealthSummary().directCount} Direct P2P · ${s.linkHealthSummary().derpCount} DERP`
              : "Start node to discover Tailnet machines"
          }
          icon="globe"
          tone={s.linkHealthSummary().directCount > 0 ? "success" : "warning"}
          onPress={() => s.activeTab.set("remote")}
        />
      </View>

      {/* Active Sessions Quick Panel */}
      <View class="flex-row gap-4">
        <Card
          class="flex-1"
          title="Shared Local Slots"
          subtitle="Exported to Tailnet peers (Port-Sticky)"
          right={
            <ActionButton
              label="Manage"
              variant="ghost"
              size="sm"
              onPress={() => s.activeTab.set("local")}
            />
          }
        >
          <If
            when={s.sharedSlots().length > 0}
            else={
              <Text class="py-3 text-xs text-muted-foreground">
                No local USB ports shared yet. Go to Local USB to lock & share a physical slot.
              </Text>
            }
          >
            <View class="gap-2">
              <Each of={s.sharedSlots()} key={(slot) => slot.slot_id}>
                {(slot) => {
                  const st = () => getSlotStateMeta(slot().state);
                  const mode = () =>
                    slot().current_device
                      ? getModeMeta(slot().current_device!.inferred_mode)
                      : null;
                  return (
                    <View class="flex-row items-center justify-between gap-2 rounded-lg border border-border bg-surface-subtle px-3 py-2">
                      <View class="flex-1 gap-0.5">
                        <View class="flex-row items-center gap-2">
                          <Text class="font-mono text-xs font-semibold text-foreground">
                            {slot().slot_id}
                          </Text>
                          <If when={mode()}>
                            {(m) => <Badge label={m().shortLabel} tone={m().tone} />}
                          </If>
                          <Badge label={st().label} tone={st().tone} dot={st().dot} />
                        </View>
                        <Text class="truncate text-xs text-muted-foreground">
                          {slot().current_device
                            ? formatDeviceName(slot().current_device!)
                            : "Waiting for device on physical slot"}
                          {slot().active_lease_holder
                            ? ` · Leased by ${slot().active_lease_holder}`
                            : ""}
                        </Text>
                      </View>
                      <ActionButton
                        label="Unshare"
                        variant="outline"
                        size="sm"
                        onPress={() => void s.unshareSlot(slot().slot_id)}
                      />
                    </View>
                  );
                }}
              </Each>
            </View>
          </If>
        </Card>

        <Card
          class="flex-1"
          title="Active Remote Attachments"
          subtitle="Attached virtual USB devices on this machine"
          right={
            <ActionButton
              label="Browse Peers"
              variant="ghost"
              size="sm"
              onPress={() => s.activeTab.set("remote")}
            />
          }
        >
          <If
            when={s.attachments().length > 0}
            else={
              <Text class="py-3 text-xs text-muted-foreground">
                No remote slots attached. Select an online peer in Remote USB to attach a device.
              </Text>
            }
          >
            <View class="gap-2">
              <Each of={s.attachments()} key={(att) => att.attachment_id}>
                {(att) => {
                  const st = () => getSlotStateMeta(att().state);
                  const peerLink = () => {
                    const p = s.peers().find((x) => x.hostname === att().peer_addr);
                    return describeLinkPath(p?.link_path, p?.rtt_ms);
                  };
                  return (
                    <View class="flex-row items-center justify-between gap-2 rounded-lg border border-border bg-surface-subtle px-3 py-2">
                      <View class="flex-1 gap-0.5">
                        <View class="flex-row items-center gap-2">
                          <Text class="font-mono text-xs font-semibold text-foreground">
                            {att().attachment_id}
                          </Text>
                          <Badge label={st().label} tone={st().tone} dot={st().dot} />
                          <If when={peerLink().kind === "derp"}>
                            <Badge label="DERP" tone="warning" />
                          </If>
                        </View>
                        <Text class="truncate font-mono text-[11px] text-muted-foreground">
                          {att().local_bridge_addr ?? "Bridge pending"}
                          {att().sticky ? " · Sticky Auto-Reattach" : ""}
                        </Text>
                      </View>
                      <ActionButton
                        label="Detach"
                        variant="outline"
                        size="sm"
                        onPress={() => void s.detachAttachment(att().attachment_id)}
                      />
                    </View>
                  );
                }}
              </Each>
            </View>
          </If>
        </Card>
      </View>

      {/* Compact Live Daemon Output Console */}
      <If when={s.logs().length > 0}>
        <Card
          title="Daemon Activity Log"
          subtitle="Live stream from `tailcable up` and local control actions"
          right={
            <ActionButton
              label="Clear"
              variant="ghost"
              size="sm"
              onPress={() => s.clearLogs()}
            />
          }
        >
          <View class="gap-1 rounded-lg border border-border bg-surface-subtle p-3">
            <Each of={s.logs().slice(-8)} key={(entry) => entry.id}>
              {(entry) => (
                <View class="flex-row items-start gap-2">
                  <Text class="font-mono text-[11px] text-muted-foreground">{entry().time}</Text>
                  <Text
                    class={`flex-1 font-mono text-[11px] ${
                      entry().stream === "stderr"
                        ? "text-danger-text"
                        : entry().stream === "ui"
                          ? "text-info-text"
                          : "text-foreground"
                    }`}
                  >
                    {entry().text}
                  </Text>
                </View>
              )}
            </Each>
          </View>
        </Card>
      </If>
    </Scroll>
  );
}
