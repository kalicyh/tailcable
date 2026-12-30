import { Image, Text, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import logoAsset from "../../assets/logo.svg";
import { formatTimestamp } from "../lib/format";
import type { AppStore, NodeDisplayState } from "../lib/store";
import type { NavTab, ThemePreference } from "../lib/types";
import { Badge } from "../ui/Badge";
import { Icon, type IconName } from "../ui/Icon";
import { SwitchControl } from "../ui/SwitchControl";

function nodeDotClass(state: NodeDisplayState): string {
  switch (state) {
    case "online":
      return "bg-success";
    case "needs_login":
    case "starting":
      return "bg-warning";
    default:
      return "bg-muted-foreground";
  }
}

function nodeLabel(state: NodeDisplayState): string {
  switch (state) {
    case "online":
      return "Online";
    case "needs_login":
      return "Needs Login";
    case "starting":
      return "Starting...";
    default:
      return "Offline";
  }
}

function NavRow(props: {
  id: NavTab;
  label: string;
  sublabel: string;
  icon: IconName;
  selected: boolean;
  badgeText?: string | null;
  badgeTone?: "neutral" | "success" | "warning" | "danger" | "info";
  onPress: () => void;
}) {
  return (
    <BaseButton
      testID={`nav-${props.id}`}
      selected={props.selected}
      accessibilityLabel={props.label}
      onPress={props.onPress}
      class="flex-row items-center justify-between gap-2 rounded-lg px-2.5 py-2 hover:bg-sidebar-accent active:bg-sidebar-accent/80 selected:bg-card selected:border selected:border-border transition-colors"
    >
      <View class="flex-1 flex-row items-center gap-2.5">
        <Icon
          name={props.icon}
          size={16}
          color={props.selected ? "primary" : "muted-foreground"}
        />
        <View class="flex-1">
          <Text
            class={`text-sm ${props.selected ? "font-semibold text-foreground" : "font-medium text-sidebar-foreground"}`}
          >
            {props.label}
          </Text>
          <Text class="text-[11px] text-muted-foreground">{props.sublabel}</Text>
        </View>
      </View>
      <If when={props.badgeText}>
        {(txt) => <Badge label={txt()} tone={props.badgeTone ?? "neutral"} />}
      </If>
    </BaseButton>
  );
}

function ThemeChip(props: {
  pref: ThemePreference;
  label: string;
  icon: IconName;
  active: boolean;
  onPress: () => void;
}) {
  return (
    <BaseButton
      testID={`theme-${props.pref}`}
      selected={props.active}
      accessibilityLabel={`Theme: ${props.label}`}
      onPress={props.onPress}
      class="flex-1 flex-row items-center justify-center gap-1 rounded-md py-1.5 hover:bg-sidebar-accent selected:bg-card selected:border selected:border-border transition-colors"
    >
      <Icon name={props.icon} size={13} color={props.active ? "foreground" : "muted-foreground"} />
      <Text
        class={`text-[11px] ${props.active ? "font-semibold text-foreground" : "font-medium text-muted-foreground"}`}
      >
        {props.label}
      </Text>
    </BaseButton>
  );
}

export function Sidebar(props: { store: AppStore }) {
  const s = props.store;

  const selfHostname = () =>
    s.meshStatus()?.self_node?.hostname ||
    s.config().hostname ||
    "Local Node";

  const selfIp = () => s.meshStatus()?.self_node?.tailnet_ips?.[0] ?? "Not connected";

  const doctorBadgeTone = () => {
    const reports = s.doctorReports();
    if (reports.some((r) => r.status === "fail")) return "danger" as const;
    if (reports.some((r) => r.status === "warn")) return "warning" as const;
    if (reports.length > 0) return "success" as const;
    return "neutral" as const;
  };

  const doctorBadgeText = () => {
    const issues = s.doctorIssueCount();
    if (issues > 0) return String(issues);
    if (s.doctorReports().length > 0) return "OK";
    return null;
  };

  return (
    <View class="w-[248px] justify-between border-r border-sidebar-border bg-sidebar p-3.5">
      <View class="gap-4">
        {/* Brand Lockup */}
        <View class="flex-row items-center justify-between px-1 pt-0.5">
          <View class="flex-row items-center gap-2.5">
            <Image src={logoAsset} style={{ width: 30, height: 30, borderRadius: 8 }} />
            <View>
              <Text class="text-sm font-bold tracking-tight text-sidebar-foreground">
                TailCable
              </Text>
              <Text class="text-[11px] text-muted-foreground">USB over Tailnet</Text>
            </View>
          </View>
          <Badge label="v0.1" tone="neutral" mono />
        </View>

        {/* Compact Node Status Card */}
        <View class="gap-2 rounded-xl border border-sidebar-border bg-card p-3">
          <View class="flex-row items-center justify-between gap-2">
            <View class="flex-row items-center gap-2">
              <View class={`h-2 w-2 rounded-full ${nodeDotClass(s.nodeState())}`} />
              <Text class="text-xs font-semibold text-card-foreground">
                {nodeLabel(s.nodeState())}
              </Text>
            </View>
            <If when={s.demoMode()}>
              <Badge label="Demo" tone="info" />
            </If>
          </View>
          <View class="gap-0.5">
            <Text class="truncate text-xs font-medium text-foreground">{selfHostname()}</Text>
            <Text class="truncate font-mono text-[11px] text-muted-foreground">{selfIp()}</Text>
          </View>
        </View>

        {/* Primary Navigation */}
        <View class="gap-1">
          <Text class="px-2 pb-1 text-[10px] font-semibold uppercase tracking-wider text-muted-foreground">
            Workspace
          </Text>
          <NavRow
            id="overview"
            label="Overview"
            sublabel="Node & Connection"
            icon="activity"
            selected={s.activeTab() === "overview"}
            onPress={() => s.activeTab.set("overview")}
          />
          <NavRow
            id="local"
            label="Local USB"
            sublabel="本机共享 · Host A"
            icon="usb"
            selected={s.activeTab() === "local"}
            badgeText={s.localDevices().length > 0 ? String(s.localDevices().length) : null}
            badgeTone={s.sharedSlots().length > 0 ? "info" : "neutral"}
            onPress={() => s.activeTab.set("local")}
          />
          <NavRow
            id="remote"
            label="Remote USB"
            sublabel="远端刷机 · Client B"
            icon="server"
            selected={s.activeTab() === "remote"}
            badgeText={
              s.attachments().length > 0
                ? String(s.attachments().length)
                : s.peers().filter((p) => p.online).length > 0
                  ? String(s.peers().filter((p) => p.online).length)
                  : null
            }
            badgeTone={s.attachments().length > 0 ? "success" : "neutral"}
            onPress={() => s.activeTab.set("remote")}
          />
          <NavRow
            id="doctor"
            label="Doctor"
            sublabel="环境体检 · Drivers"
            icon="shield-check"
            selected={s.activeTab() === "doctor"}
            badgeText={doctorBadgeText()}
            badgeTone={doctorBadgeTone()}
            onPress={() => s.activeTab.set("doctor")}
          />
        </View>
      </View>

      {/* Sidebar Footer: Appearance & Preview Toggle */}
      <View class="gap-3 border-t border-sidebar-border pt-3">
        <View class="gap-1.5">
          <SwitchControl
            testID="demo-mode-switch"
            label="Demo Preview"
            description="Explore sample USB & peers"
            checked={s.demoMode()}
            onChange={(on) => s.setDemoMode(on)}
          />
        </View>

        <View class="flex-row gap-1 rounded-lg bg-secondary p-1">
          <ThemeChip
            pref="light"
            label="Light"
            icon="sun"
            active={s.themePref() === "light"}
            onPress={() => s.setThemePreference("light")}
          />
          <ThemeChip
            pref="dark"
            label="Dark"
            icon="moon"
            active={s.themePref() === "dark"}
            onPress={() => s.setThemePreference("dark")}
          />
          <ThemeChip
            pref="system"
            label="Auto"
            icon="monitor"
            active={s.themePref() === "system"}
            onPress={() => s.setThemePreference("system")}
          />
        </View>

        <View class="flex-row items-center justify-between px-1">
          <Text class="text-[11px] text-muted-foreground">
            Synced {formatTimestamp(s.lastUpdated())}
          </Text>
          <Text class="font-mono text-[10px] text-muted-foreground">
            {s.demoMode() ? "preview" : s.resolvedBinary() ? "cli-ok" : "standby"}
          </Text>
        </View>
      </View>
    </View>
  );
}
