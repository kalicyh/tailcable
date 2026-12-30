import { platform, Scroll, signal, Text, View } from "nsh";
import process from "process";
import { extractRemediationCommand, formatDoctorTitle, formatOsLabel } from "../lib/format";
import type { I18nKey } from "../lib/i18n";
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
  osKey: I18nKey;
  nameKey: I18nKey;
  roleKey: I18nKey;
  command: string;
}

const DRIVER_CHEATSHEET: QuickDriverItem[] = [
  {
    id: "usbip-win2",
    osKey: "doctor.ref.winClient.os",
    nameKey: "doctor.ref.winClient.name",
    roleKey: "doctor.ref.winClient.role",
    command: "winget install --exact vadimgrn.usbip-win2",
  },
  {
    id: "usbipd-win",
    osKey: "doctor.ref.winHost.os",
    nameKey: "doctor.ref.winHost.name",
    roleKey: "doctor.ref.winHost.role",
    command: "winget install --exact dorssel.usbipd-win",
  },
  {
    id: "vhci-hcd",
    osKey: "doctor.ref.linuxClient.os",
    nameKey: "doctor.ref.linuxClient.name",
    roleKey: "doctor.ref.linuxClient.role",
    command: "sudo modprobe vhci-hcd",
  },
  {
    id: "vfkit",
    osKey: "doctor.ref.macosClient.os",
    nameKey: "doctor.ref.macosClient.name",
    roleKey: "doctor.ref.macosClient.role",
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
    await s.copyText(cmd, s.t("toast.copiedCmd", { cmd }));
    copiedKey.set(key);
    setTimeout(() => {
      if (copiedKey() === key) copiedKey.set(null);
    }, 2200);
  }

  return (
    <Scroll class="flex-1" contentClass="p-6 gap-5">
      {/* Summary Header Card */}
      <Card
        title={s.t("doctor.header.title")}
        subtitle={s.t("doctor.header.sub", {
          os: formatOsLabel(platform.os),
          arch: process.arch,
        })}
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
              label={s.t("doctor.rerun")}
              icon="refresh"
              variant="primary"
              size="sm"
              busy={s.refreshing()}
              onPress={() => void s.runDoctor()}
            />
          </View>
        }
      >
        <Text class="text-xs leading-5 text-muted-foreground">{s.t("doctor.intro")}</Text>
      </Card>

      {/* Diagnostic Check Cards */}
      <If
        when={s.doctorReports().length > 0}
        else={
          <EmptyState
            icon="shield-check"
            title={s.t("doctor.empty.title")}
            description={s.t("doctor.empty.desc")}
            actions={
              <ActionButton
                label={s.t("doctor.empty.run")}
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
                            {formatDoctorTitle(report(), s.locale())}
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
                              <Text class="flex-1 select-text font-mono text-xs text-foreground">
                                {commandText()}
                              </Text>
                              <ActionButton
                                testID={`copy-fix-${report().name}`}
                                label={isCopied() ? s.t("action.copied") : s.t("action.copyFix")}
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
      <Card title={s.t("doctor.ref.title")} subtitle={s.t("doctor.ref.sub")}>
        <View class="gap-2.5">
          <Each of={DRIVER_CHEATSHEET} key={(item) => item.id}>
            {(item) => {
              const isCopied = () => copiedKey() === `ref:${item().id}`;
              return (
                <View class="flex-row items-center justify-between gap-4 rounded-xl border border-border bg-surface-subtle px-3.5 py-3">
                  <View class="flex-1 gap-1">
                    <View class="flex-row items-center gap-2">
                      <Text class="text-xs font-semibold text-foreground">
                        {s.t(item().nameKey)}
                      </Text>
                      <Badge label={s.t(item().osKey)} tone="neutral" />
                    </View>
                    <Text class="text-[11px] leading-4 text-muted-foreground">
                      {s.t(item().roleKey)}
                    </Text>
                    <Text class="select-text font-mono text-[11px] text-primary">
                      {item().command}
                    </Text>
                  </View>
                  <ActionButton
                    testID={`copy-ref-${item().id}`}
                    label={isCopied() ? s.t("action.copied") : s.t("action.copy")}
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
