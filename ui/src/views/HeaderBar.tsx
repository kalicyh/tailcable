import { Text, View } from "nsh";
import type { AppStore } from "../lib/store";
import type { NavTab } from "../lib/types";
import { Badge } from "../ui/Badge";
import { ActionButton } from "../ui/Button";

function tabHeading(tab: NavTab): { title: string; subtitle: string } {
  switch (tab) {
    case "overview":
      return {
        title: "Node Overview",
        subtitle: "Embedded Tailnet node, link health, and active USB leases",
      };
    case "local":
      return {
        title: "Local USB Devices",
        subtitle: "Host A · Bind physical ports sticky across ADB, Fastboot, EDL & DFU reboots",
      };
    case "remote":
      return {
        title: "Remote Peers & USB",
        subtitle: "Client B · Attach remote hardware slots with sticky auto-reattach",
      };
    case "doctor":
      return {
        title: "Environment Doctor",
        subtitle: "Verify OS virtual USB drivers, permissions, and flashing prerequisites",
      };
  }
}

export function HeaderBar(props: { store: AppStore }) {
  const s = props.store;
  const heading = () => tabHeading(s.activeTab());

  const linkPill = () => {
    const h = s.linkHealthSummary();
    if (h.kind === "direct") {
      const rtt =
        h.minDirectRttMs !== null
          ? ` · ${h.minDirectRttMs < 10 ? h.minDirectRttMs.toFixed(1) : Math.round(h.minDirectRttMs)} ms`
          : "";
      return {
        label: `Direct P2P (${h.directCount})${rtt}`,
        tone: "success" as const,
        dot: true,
      };
    }
    if (h.kind === "derp") {
      return {
        label: `DERP Relay (${h.derpCount}) · Slow`,
        tone: "warning" as const,
        dot: true,
      };
    }
    if (h.kind === "idle") {
      return {
        label: `Tailnet Ready · ${h.onlinePeers} peers`,
        tone: "info" as const,
        dot: true,
      };
    }
    return {
      label: s.nodeState() === "needs_login" ? "Awaiting Login" : "Node Offline",
      tone: s.nodeState() === "needs_login" ? ("warning" as const) : ("neutral" as const),
      dot: true,
    };
  };

  const isRunning = () => {
    const st = s.nodeState();
    return st === "online" || st === "needs_login" || st === "starting";
  };

  return (
    <View class="h-16 flex-row items-center justify-between gap-4 border-b border-border bg-card px-6">
      <View class="flex-1 gap-0.5">
        <Text role="header" class="text-base font-semibold text-card-foreground">
          {heading().title}
        </Text>
        <Text class="truncate text-xs text-muted-foreground">{heading().subtitle}</Text>
      </View>

      <View class="flex-row items-center gap-2.5">
        <Badge label={linkPill().label} tone={linkPill().tone} dot={linkPill().dot} />

        <ActionButton
          testID="header-refresh-btn"
          label="Refresh"
          icon="refresh"
          variant="outline"
          size="sm"
          busy={s.refreshing()}
          onPress={() => void s.refreshAll(s.activeTab() === "doctor")}
        />

        <If
          when={isRunning()}
          else={
            <ActionButton
              testID="header-start-btn"
              label="Start Node"
              icon="play"
              variant="primary"
              size="sm"
              busy={s.busyAction() === "start"}
              onPress={() => void s.startNode()}
            />
          }
        >
          <ActionButton
            testID="header-stop-btn"
            label="Stop Node"
            icon="square"
            variant="danger"
            size="sm"
            busy={s.busyAction() === "stop"}
            onPress={() => void s.stopNode()}
          />
        </If>
      </View>
    </View>
  );
}
