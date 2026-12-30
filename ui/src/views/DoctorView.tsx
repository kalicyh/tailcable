import { platform, Scroll, signal, Text, View } from "nsh";
import process from "process";
import { extractRemediationCommand, formatDoctorTitle } from "../lib/format";
import type { AppStore } from "../lib/store";
import type { BadgeTone, DoctorStatus } from "../lib/types";
import { Badge } from "../ui/Badge";
import { ActionButton } from "../ui/Button";
import { Card } from "../ui/Card";
import { EmptyState } from "../ui/EmptyState";
import { Icon, type IconColorToken, type IconName } from "../ui/Icon";

function statusVisual(status: DoctorStatus): {
  label: string;
  tone: BadgeTone;
  icon: IconName;
  iconColor: IconColorToken;
} {
  switch (status) {
    case "ok":
      return {
        label: "OK",
        tone: "success",
        icon: "check-circle",
        iconColor: "success-text",
      };
    case "warn":
      return {
        label: "WARN",
        tone: "warning",
        icon: "alert-triangle",
        iconColor: "warning-text",
      };
    default:
      return {
        label: "FAIL",
        tone: "danger",
        icon: "x-circle",
        iconColor: "danger-text",
      };
  }
}

interface QuickDriverItem {
  id: string;
  os: string;
  name: string;
  role: string;
  command: string;
}

const DRIVER_CHEATSHEET: QuickDriverItem[] = [
  {
    id: "usbip-win2",
    os: "Windows · Client B",
    name: "usbip-win2 (Signed VHCI Driver)",
    role: "Required on Windows flashing clients to attach remote ADB / Fastboot / EDL USB devices natively.",
    command: "winget install --exact vadimgrn.usbip-win2",
  },
  {
    id: "usbipd-win",
    os: "Windows · Host A",
    name: "usbipd-win (Host USB Capture)",
    role: "Optional on Windows hosts to bind non-WinUSB vendor devices cleanly for USB/IP export.",
    command: "winget install --exact dorssel.usbipd-win",
  },
  {
    id: "vhci-hcd",
    os: "Linux · Client B",
    name: "vhci_hcd (Kernel Virtual USB)",
    role: "Loads the upstream Linux kernel USB/IP virtual host controller for zero-overhead client attach.",
    command: "sudo modprobe vhci-hcd",
  },
  {
    id: "vfkit",
    os: "macOS · Client B",
    name: "vfkit (Apple Virtualization Micro-VM)",
    role: "Enables full Fastboot / EDL 9008 / DFU client flashing on macOS alongside native UART & ADB fast-path.",
    command: "brew install vfkit",
  },
];

export function DoctorView(props: { store: AppStore }) {
  const s = props.store;
  const copiedKey = signal<string | null>(null);

  const okCount = () => s.doctorReports().filter((r) => r.status === "ok").length;
  const warnCount = () => s.doctorReports().filter((r) => r.status === "warn").length;
  const failCount = () => s.doctorReports().filter((r) => r.status === "fail").length;

  async function copyCommand(key: string, cmd: string) {
    await s.copyText(cmd, `Copied command: ${cmd}`);
    copiedKey.set(key);
    setTimeout(() => {
      if (copiedKey() === key) copiedKey.set(null);
    }, 2200);
  }

  return (
    <Scroll class="flex-1" contentClass="p-6 gap-5">
      {/* Summary Header Card */}
      <Card
        title="System & Driver Readiness"
        subtitle={`Host platform: ${platform.os} (${process.arch}) · Live output from \`tailcable --json doctor\``}
        right={
          <View class="flex-row items-center gap-2">
            <Badge label={`${okCount()} OK`} tone="success" />
            <If when={warnCount() > 0}>
              <Badge label={`${warnCount()} WARN`} tone="warning" />
            </If>
            <If when={failCount() > 0}>
              <Badge label={`${failCount()} FAIL`} tone="danger" />
            </If>
            <ActionButton
              testID="doctor-rerun-btn"
              label="Re-run Checks"
              icon="refresh"
              variant="primary"
              size="sm"
              busy={s.refreshing()}
              onPress={() => void s.runDoctor()}
            />
          </View>
        }
      >
        <Text class="text-xs leading-5 text-muted-foreground">
          TailCable uses native OS USB topology on Host A and platform virtual USB drivers on
          Client B (`usbip-win2` on Windows, `vhci_hcd` on Linux, and `vfkit` Micro-VM or zero-VM
          UART/ADB fast-path on macOS).
        </Text>
      </Card>

      {/* Diagnostic Check Cards */}
      <If
        when={s.doctorReports().length > 0}
        else={
          <EmptyState
            icon="shield-check"
            title="No Diagnostic Results Yet"
            description="Run `tailcable doctor` to verify USB permissions, virtual host controller drivers, and flashing readiness on this machine."
            actions={
              <ActionButton
                label="Run Diagnostics"
                icon="shield-check"
                variant="primary"
                size="sm"
                onPress={() => void s.runDoctor()}
              />
            }
          />
        }
      >
        <View class="gap-3">
          <Each of={s.doctorReports()} key={(report) => report.name}>
            {(report) => {
              const vis = () => statusVisual(report().status);
              const cmd = () => extractRemediationCommand(report().remediation);
              const isCopied = () => copiedKey() === report().name;

              return (
                <View
                  testID={`doctor-item-${report().name}`}
                  class="rounded-xl border border-border bg-card p-4 gap-3"
                >
                  <View class="flex-row items-start justify-between gap-3">
                    <View class="flex-1 flex-row items-start gap-3">
                      <View class="pt-0.5">
                        <Icon name={vis().icon} size={18} color={vis().iconColor} />
                      </View>
                      <View class="flex-1 gap-1">
                        <View class="flex-row flex-wrap items-center gap-2">
                          <Text class="text-sm font-semibold text-card-foreground">
                            {formatDoctorTitle(report())}
                          </Text>
                          <Badge label={vis().label} tone={vis().tone} mono />
                          <Text class="font-mono text-[11px] text-muted-foreground">
                            {report().name}
                          </Text>
                        </View>
                        <Text class="text-xs leading-5 text-muted-foreground">
                          {report().summary}
                        </Text>
                      </View>
                    </View>
                  </View>

                  <If when={report().remediation}>
                    {(remediation) => (
                      <View class="gap-2 rounded-lg border border-border bg-surface-subtle p-3">
                        <Text class="text-xs leading-5 text-foreground">{remediation()}</Text>
                        <If when={cmd()}>
                          {(commandText) => (
                            <View class="flex-row items-center justify-between gap-2 rounded-lg border border-border bg-background px-3 py-2">
                              <Text
                                class="flex-1 select-text font-mono text-xs text-foreground"
                              >
                                {commandText()}
                              </Text>
                              <ActionButton
                                testID={`copy-fix-${report().name}`}
                                label={isCopied() ? "Copied!" : "Copy Fix"}
                                icon={isCopied() ? "check-circle" : "copy"}
                                variant={isCopied() ? "success" : "outline"}
                                size="sm"
                                onPress={() => void copyCommand(report().name, commandText())}
                              />
                            </View>
                          )}
                        </If>
                      </View>
                    )}
                  </If>
                </View>
              );
            }}
          </Each>
        </View>
      </If>

      {/* Cross-Platform Driver Quick Reference */}
      <Card
        title="Cross-Platform Driver Quick Reference"
        subtitle="One-click copyable commands for Windows, Linux, and macOS hosts & flashing clients"
      >
        <View class="gap-2.5">
          <Each of={DRIVER_CHEATSHEET} key={(item) => item.id}>
            {(item) => {
              const isCopied = () => copiedKey() === `ref:${item().id}`;
              return (
                <View class="flex-row items-center justify-between gap-4 rounded-xl border border-border bg-surface-subtle px-3.5 py-3">
                  <View class="flex-1 gap-1">
                    <View class="flex-row items-center gap-2">
                      <Text class="text-xs font-semibold text-foreground">{item().name}</Text>
                      <Badge label={item().os} tone="neutral" />
                    </View>
                    <Text class="text-[11px] leading-4 text-muted-foreground">{item().role}</Text>
                    <Text class="select-text font-mono text-[11px] text-primary">
                      {item().command}
                    </Text>
                  </View>
                  <ActionButton
                    testID={`copy-ref-${item().id}`}
                    label={isCopied() ? "Copied!" : "Copy"}
                    icon={isCopied() ? "check-circle" : "copy"}
                    variant={isCopied() ? "success" : "outline"}
                    size="sm"
                    onPress={() => void copyCommand(`ref:${item().id}`, item().command)}
                  />
                </View>
              );
            }}
          </Each>
        </View>
      </Card>
    </Scroll>
  );
}
