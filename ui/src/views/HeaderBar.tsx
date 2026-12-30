import { Text, View } from "nsh";
import type { AppStore } from "../lib/store";
import { Badge } from "../ui/Badge";
import { ActionButton } from "../ui/Button";

export function HeaderBar(props: { store: AppStore }) {
  const s = props.store;

  const heading = () => {
    switch (s.activeTab()) {
      case "topology":
        return { title: s.t("header.topology.title"), subtitle: s.t("header.topology.sub") };
      case "local":
        return { title: s.t("header.local.title"), subtitle: s.t("header.local.sub") };
      case "remote":
        return { title: s.t("header.remote.title"), subtitle: s.t("header.remote.sub") };
      case "doctor":
        return { title: s.t("header.doctor.title"), subtitle: s.t("header.doctor.sub") };
      case "settings":
        return { title: s.t("header.settings.title"), subtitle: s.t("header.settings.sub") };
    }
  };

  const linkPill = () => {
    const h = s.linkHealthSummary();
    if (h.kind === "direct") {
      const rtt =
        h.minDirectRttMs !== null
          ? ` · ${h.minDirectRttMs < 10 ? h.minDirectRttMs.toFixed(1) : Math.round(h.minDirectRttMs)} ms`
          : "";
      return {
        label: `${s.t("status.directP2pCount", { count: h.directCount })}${rtt}`,
        tone: "success" as const,
        dot: true,
      };
    }
    if (h.kind === "derp") {
      return {
        label: s.t("status.derpRelayCount", { count: h.derpCount }),
        tone: "warning" as const,
        dot: true,
      };
    }
    if (h.kind === "idle") {
      return {
        label: s.t("status.tailnetReady", { count: h.onlinePeers }),
        tone: "info" as const,
        dot: true,
      };
    }
    return {
      label:
        s.nodeState() === "needs_login"
          ? s.t("status.awaitingLogin")
          : s.t("status.nodeOffline"),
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
          label={s.t("action.refresh")}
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
              label={s.t("action.startNode")}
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
            label={s.t("action.stopNode")}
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
