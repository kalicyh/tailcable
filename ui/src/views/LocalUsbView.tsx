import { computed, Scroll, signal, Text, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import {
  formatCompanions,
  formatDeviceName,
  formatSlotId,
  formatSpeed,
  formatVidPid,
  getModeMeta,
  getSlotStateMeta,
} from "../lib/format";
import type { I18nKey } from "../lib/i18n";
import type { AppStore } from "../lib/store";
import type { LocalUsbDeviceInfo } from "../lib/types";
import { Badge } from "../ui/Badge";
import { Banner } from "../ui/Banner";
import { ActionButton } from "../ui/Button";
import { EmptyState } from "../ui/EmptyState";
import { Field } from "../ui/Field";
import { Icon, type IconName } from "../ui/Icon";
import { Modal } from "../ui/Modal";
import { SwitchControl } from "../ui/SwitchControl";

type DeviceFilter = "all" | "flashing" | "debug" | "shared";

function deviceIcon(mode: LocalUsbDeviceInfo["device"]["inferred_mode"]): IconName {
  switch (mode) {
    case "adb":
    case "fastboot":
    case "qualcomm_edl":
    case "mtk_brom":
    case "dfu":
      return "smartphone";
    case "cdc_serial":
      return "terminal";
    case "jtag_swd":
    case "uf2_mass_storage":
      return "cpu";
    default:
      return "usb";
  }
}

export function LocalUsbView(props: { store: AppStore }) {
  const s = props.store;
  const filter = signal<DeviceFilter>("all");

  // Share Policy Modal State
  const shareTarget = signal<LocalUsbDeviceInfo | null>(null);
  const selectedAllowPeers = signal<string[]>([]);
  const customPeersInput = signal("");
  const allowTagsInput = signal("");
  const exclusiveLease = signal(true);

  const filteredDevices = computed(() => {
    const f = filter();
    return s.localDevices().filter((dev) => {
      if (f === "all") return true;
      if (f === "shared") return dev.shared;
      const meta = getModeMeta(dev.device.inferred_mode, s.locale());
      if (f === "flashing") return meta.category === "flashing";
      if (f === "debug") return meta.category === "debug";
      return true;
    });
  });

  function openShareModal(dev: LocalUsbDeviceInfo) {
    shareTarget.set(dev);
    selectedAllowPeers.set([]);
    customPeersInput.set("");
    allowTagsInput.set("");
    exclusiveLease.set(true);
  }

  function togglePeerAllow(hostname: string) {
    selectedAllowPeers.update((list) =>
      list.includes(hostname) ? list.filter((x) => x !== hostname) : [...list, hostname],
    );
  }

  async function confirmShare() {
    const target = shareTarget();
    if (!target) return;
    const extraPeers = customPeersInput()
      .split(",")
      .map((x) => x.trim())
      .filter(Boolean);
    const allowPeers = Array.from(new Set([...selectedAllowPeers(), ...extraPeers]));
    const allowTags = allowTagsInput()
      .split(",")
      .map((x) => x.trim())
      .filter(Boolean);

    const ok = await s.shareLocalDevice({
      port: formatSlotId(target.slot),
      allowPeers,
      allowTags,
      exclusive: exclusiveLease(),
    });
    if (ok) {
      shareTarget.set(null);
    }
  }

  const sharedSlotForDevice = (dev: LocalUsbDeviceInfo) => {
    const canonical = formatSlotId(dev.slot);
    return (
      s.sharedSlots().find((slot) => slot.slot_id === canonical || slot.busid === dev.busid) ??
      null
    );
  };

  const filters: { id: DeviceFilter; labelKey: I18nKey }[] = [
    { id: "all", labelKey: "local.filter.all" },
    { id: "flashing", labelKey: "local.filter.flashing" },
    { id: "debug", labelKey: "local.filter.debug" },
    { id: "shared", labelKey: "local.filter.shared" },
  ];

  return (
    <Scroll class="flex-1" contentClass="p-6 gap-4">
      {/* Toolbar: Filters & Refresh */}
      <View class="flex-row items-center justify-between gap-3">
        <View class="flex-row flex-wrap gap-1.5">
          <Each of={filters} key={(item) => item.id}>
            {(item) => (
              <BaseButton
                testID={`filter-${item().id}`}
                selected={filter() === item().id}
                onPress={() => filter.set(item().id)}
                class="rounded-lg border border-border bg-card px-3 py-1.5 hover:bg-secondary selected:border-primary selected:bg-primary/10 transition-colors"
              >
                <Text
                  class={`text-xs ${filter() === item().id ? "font-semibold text-primary" : "font-medium text-muted-foreground"}`}
                >
                  {s.t(item().labelKey)}
                </Text>
              </BaseButton>
            )}
          </Each>
        </View>

        <ActionButton
          testID="local-scan-btn"
          label={s.t("action.scanUsb")}
          icon="refresh"
          variant="outline"
          size="sm"
          busy={s.refreshing()}
          onPress={() => void s.refreshAll(false)}
        />
      </View>

      {/* Notice when daemon is offline */}
      <If when={s.nodeState() === "offline"}>
        <Banner
          tone="info"
          title={s.t("local.offlineBanner.title")}
          message={s.t("local.offlineBanner.msg")}
          actions={
            <ActionButton
              label={s.t("action.startNode")}
              icon="play"
              variant="primary"
              size="sm"
              onPress={() => void s.startNode()}
            />
          }
        />
      </If>

      {/* Device Cards */}
      <If
        when={filteredDevices().length > 0}
        else={
          <EmptyState
            icon="usb"
            title={
              s.localDevices().length === 0
                ? s.t("local.empty.noneTitle")
                : s.t("local.empty.filterTitle")
            }
            description={
              s.localDevices().length === 0
                ? s.t("local.empty.noneDesc")
                : s.t("local.empty.filterDesc")
            }
            actions={
              <ActionButton
                label={s.t("action.scanUsb")}
                icon="refresh"
                variant="primary"
                size="sm"
                onPress={() => void s.refreshAll(false)}
              />
            }
          />
        }
      >
        <View class="gap-3">
          <Each of={filteredDevices()} key={(dev) => `${dev.busid}:${formatSlotId(dev.slot)}`}>
            {(dev) => {
              const slotId = () => formatSlotId(dev().slot);
              const companions = () => formatCompanions(dev().slot);
              const modeMeta = () => getModeMeta(dev().device.inferred_mode, s.locale());
              const speedMeta = () => formatSpeed(dev().device.speed);
              const vidPid = () => formatVidPid(dev().device.vid, dev().device.pid);
              const sharedSlot = () => sharedSlotForDevice(dev());
              const isShared = () => dev().shared || Boolean(sharedSlot());
              const slotState = () =>
                sharedSlot() ? getSlotStateMeta(sharedSlot()!.state, s.locale()) : null;

              return (
                <View
                  testID={`local-device-${slotId()}`}
                  class={`rounded-xl border bg-card p-4 gap-3 transition-colors ${
                    isShared() ? "border-primary/45" : "border-border"
                  }`}
                >
                  <View class="flex-row items-start justify-between gap-4">
                    <View class="flex-1 flex-row items-start gap-3">
                      <View
                        class={`h-10 w-10 items-center justify-center rounded-xl ${
                          isShared() ? "bg-info-surface" : "bg-secondary"
                        }`}
                      >
                        <Icon
                          name={deviceIcon(dev().device.inferred_mode)}
                          size={20}
                          color={isShared() ? "info-text" : "foreground"}
                        />
                      </View>

                      <View class="flex-1 gap-1.5">
                        <View class="flex-row flex-wrap items-center gap-2">
                          <Text class="text-sm font-semibold text-card-foreground">
                            {formatDeviceName(dev().device, s.locale())}
                          </Text>
                          <Badge label={modeMeta().label} tone={modeMeta().tone} />
                          <If when={slotState()}>
                            {(st) => (
                              <Badge label={st().label} tone={st().tone} dot={st().dot} />
                            )}
                          </If>
                        </View>

                        <View class="flex-row flex-wrap items-center gap-2">
                          <Badge label={`VID:PID ${vidPid()}`} tone="neutral" mono />
                          <Badge
                            label={s.t("topo.card.slot", { slot: slotId() })}
                            tone="info"
                            mono
                          />
                          <If when={companions().length > 0}>
                            <Badge
                              label={s.t("topo.card.companion", {
                                ports: companions().join(", "),
                              })}
                              tone="success"
                              mono
                            />
                          </If>
                          <Badge label={speedMeta().short} tone="neutral" />
                          <If when={dev().device.serial}>
                            {(sn) => (
                              <Text class="font-mono text-[11px] text-muted-foreground">
                                SN: {sn()}
                              </Text>
                            )}
                          </If>
                        </View>
                      </View>
                    </View>

                    <View class="flex-row items-center gap-2">
                      <If
                        when={isShared()}
                        else={
                          <ActionButton
                            testID={`share-btn-${slotId()}`}
                            label={s.t("local.btn.sharePort")}
                            icon="lock"
                            variant="primary"
                            size="sm"
                            disabled={s.nodeState() !== "online"}
                            busy={s.busyAction() === `share:${slotId()}`}
                            onPress={() => openShareModal(dev())}
                          />
                        }
                      >
                        <ActionButton
                          testID={`unshare-btn-${slotId()}`}
                          label={s.t("local.btn.unshare")}
                          icon="unplug"
                          variant="outline"
                          size="sm"
                          busy={s.busyAction() === `unshare:${sharedSlot()?.slot_id ?? slotId()}`}
                          onPress={() =>
                            void s.unshareSlot(sharedSlot()?.slot_id ?? slotId())
                          }
                        />
                      </If>
                    </View>
                  </View>

                  {/* Active Policy & Lease Details Strip */}
                  <If when={sharedSlot()}>
                    {(slot) => (
                      <View class="flex-row flex-wrap items-center justify-between gap-2 rounded-lg border border-border bg-surface-subtle px-3 py-2">
                        <View class="flex-row flex-wrap items-center gap-2">
                          <Icon name="lock" size={13} color="info-text" />
                          <Text class="text-xs font-medium text-foreground">
                            {s.t("local.policy.locked")}
                          </Text>
                          <Text class="text-xs text-muted-foreground">
                            ·{" "}
                            {slot().policy.exclusive
                              ? s.t("local.policy.exclusive")
                              : s.t("local.policy.sharedLease")}
                          </Text>
                          <If
                            when={
                              (slot().policy.allow_peers?.length ?? 0) > 0 ||
                              (slot().policy.allow_tags?.length ?? 0) > 0
                            }
                            else={
                              <Text class="text-xs text-muted-foreground">
                                · {s.t("local.policy.allowAll")}
                              </Text>
                            }
                          >
                            <Text class="text-xs text-muted-foreground">
                              ·{" "}
                              {s.t("local.policy.allowList", {
                                list: [
                                  ...(slot().policy.allow_peers ?? []),
                                  ...(slot().policy.allow_tags ?? []),
                                ].join(", "),
                              })}
                            </Text>
                          </If>
                        </View>

                        <If when={slot().active_lease_holder}>
                          {(holder) => (
                            <Badge
                              label={s.t("topo.card.leasedBy", { holder: holder() })}
                              tone="success"
                              dot
                            />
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

      {/* Share Port & Peer Allowlist Modal */}
      <Modal
        testID="share-port-modal"
        open={Boolean(shareTarget())}
        title={s.t("local.modal.title")}
        subtitle={
          shareTarget()
            ? s.t("local.modal.subtitle", {
                slot: formatSlotId(shareTarget()!.slot),
                device: formatDeviceName(shareTarget()!.device, s.locale()),
              })
            : ""
        }
        onClose={() => shareTarget.set(null)}
        footer={
          <View class="flex-row items-center gap-2">
            <ActionButton
              label={s.t("action.cancel")}
              variant="ghost"
              size="sm"
              onPress={() => shareTarget.set(null)}
            />
            <ActionButton
              testID="confirm-share-btn"
              label={s.t("local.modal.confirm")}
              icon="lock"
              variant="primary"
              size="sm"
              onPress={() => void confirmShare()}
            />
          </View>
        }
      >
        <View class="gap-2">
          <Text class="text-xs font-medium text-foreground">
            {s.t("local.modal.allowPeersLabel")}
          </Text>
          <If
            when={s.peers().length > 0}
            else={
              <Text class="text-xs text-muted-foreground">{s.t("local.modal.noPeersHint")}</Text>
            }
          >
            <View class="flex-row flex-wrap gap-1.5">
              <Each of={s.peers()} key={(p) => p.node_id}>
                {(peer) => {
                  const active = () => selectedAllowPeers().includes(peer().hostname);
                  return (
                    <BaseButton
                      selected={active()}
                      onPress={() => togglePeerAllow(peer().hostname)}
                      class="flex-row items-center gap-1.5 rounded-full border border-border bg-secondary px-3 py-1 hover:bg-accent selected:border-primary selected:bg-info-surface transition-colors"
                    >
                      <View
                        class={`h-1.5 w-1.5 rounded-full ${peer().online ? "bg-success" : "bg-muted-foreground"}`}
                      />
                      <Text
                        class={`font-mono text-xs ${active() ? "font-semibold text-info-text" : "text-foreground"}`}
                      >
                        {peer().hostname}
                      </Text>
                    </BaseButton>
                  );
                }}
              </Each>
            </View>
          </If>
        </View>

        <Field
          label={s.t("local.modal.extraPeersLabel")}
          value={customPeersInput()}
          placeholder={s.t("local.modal.extraPeersPlaceholder")}
          mono
          onChange={(v) => customPeersInput.set(v)}
        />

        <Field
          label={s.t("local.modal.allowTagsLabel")}
          value={allowTagsInput()}
          placeholder={s.t("local.modal.allowTagsPlaceholder")}
          mono
          onChange={(v) => allowTagsInput.set(v)}
        />

        <SwitchControl
          label={s.t("local.modal.exclusiveLabel")}
          description={s.t("local.modal.exclusiveDesc")}
          checked={exclusiveLease()}
          onChange={(checked) => exclusiveLease.set(checked)}
        />
      </Modal>
    </Scroll>
  );
}
