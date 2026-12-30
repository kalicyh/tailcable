import { Scroll, Text, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import type { AppStore } from "../lib/store";
import type { Locale, ThemePreference } from "../lib/types";
import { Banner } from "../ui/Banner";
import { ActionButton } from "../ui/Button";
import { Card } from "../ui/Card";
import { Field } from "../ui/Field";
import { Icon, type IconName } from "../ui/Icon";
import { SwitchControl } from "../ui/SwitchControl";

function SegmentedOption(props: {
  label: string;
  icon?: IconName;
  selected: boolean;
  testID?: string;
  onPress: () => void;
}) {
  return (
    <BaseButton
      testID={props.testID}
      selected={props.selected}
      onPress={props.onPress}
      class="flex-1 flex-row items-center justify-center gap-1.5 rounded-lg px-3 py-2 hover:bg-accent selected:bg-card selected:border selected:border-border transition-colors"
    >
      <If when={props.icon}>
        {(name) => (
          <Icon
            name={name()}
            size={14}
            color={props.selected ? "primary" : "muted-foreground"}
          />
        )}
      </If>
      <Text
        class={`text-xs ${props.selected ? "font-semibold text-foreground" : "font-medium text-muted-foreground"}`}
      >
        {props.label}
      </Text>
    </BaseButton>
  );
}

export function SettingsView(props: { store: AppStore }) {
  const s = props.store;

  const isRunning = () => {
    const st = s.nodeState();
    return st === "online" || st === "needs_login" || st === "starting";
  };

  const setLang = (lang: Locale) => s.setLocalePreference(lang);
  const setTheme = (pref: ThemePreference) => s.setThemePreference(pref);

  return (
    <Scroll class="flex-1" contentClass="p-6 gap-5">
      {/* Restart Hint Banner when config changed while daemon is running */}
      <If when={s.configChangedWhileRunning() && isRunning()}>
        <Banner
          testID="settings-restart-banner"
          tone="info"
          title={s.t("settings.mesh.restartNotice")}
          actions={
            <ActionButton
              testID="settings-restart-node-btn"
              label={s.t("action.restartNode")}
              icon="refresh"
              variant="primary"
              size="sm"
              busy={s.busyAction() === "start" || s.busyAction() === "stop"}
              onPress={() => void s.restartNode()}
            />
          }
        />
      </If>

      {/* Card 1: Mesh & Node Configuration */}
      <Card
        title={s.t("settings.mesh.title")}
        subtitle={s.t("settings.mesh.sub")}
      >
        <View class="gap-3.5">
          {/* Coordination Server Mode */}
          <View class="gap-1.5">
            <Text class="text-xs font-medium text-foreground">
              {s.t("settings.mesh.controlServer")}
            </Text>
            <View class="flex-row gap-1.5 rounded-xl bg-secondary p-1">
              <SegmentedOption
                testID="control-tailscale-btn"
                label={s.t("topo.nodeBar.controlTailscale")}
                icon="globe"
                selected={s.config().controlMode === "tailscale"}
                onPress={() => s.updateConfig({ controlMode: "tailscale" })}
              />
              <SegmentedOption
                testID="control-headscale-btn"
                label={s.t("topo.nodeBar.controlHeadscale")}
                icon="server"
                selected={s.config().controlMode === "headscale"}
                onPress={() => s.updateConfig({ controlMode: "headscale" })}
              />
            </View>
          </View>

          <View class="flex-row gap-3">
            <View class="flex-1">
              <Field
                testID="input-hostname"
                label={s.t("settings.mesh.hostname")}
                value={s.config().hostname}
                placeholder={s.t("settings.mesh.hostnamePlaceholder")}
                mono
                onChange={(v) => s.updateConfig({ hostname: v })}
              />
            </View>
            <If when={s.config().controlMode === "headscale"}>
              <View class="flex-1">
                <Field
                  testID="input-control-url"
                  label={s.t("settings.mesh.controlUrl")}
                  value={s.config().controlUrl}
                  placeholder={s.t("settings.mesh.controlUrlPlaceholder")}
                  mono
                  onChange={(v) => s.updateConfig({ controlUrl: v })}
                />
              </View>
            </If>
          </View>

          <Field
            testID="input-auth-key"
            label={s.t("settings.mesh.authKey")}
            value={s.config().authKey}
            placeholder={s.t("settings.mesh.authKeyPlaceholder")}
            helper={s.t("settings.mesh.authKeyHint")}
            masked
            mono
            onChange={(v) => s.updateConfig({ authKey: v })}
          />

          <View class="flex-row gap-3">
            <View class="flex-1">
              <Field
                testID="input-control-port"
                label={s.t("settings.mesh.controlPort")}
                value={s.config().controlPort}
                placeholder="32410"
                mono
                onChange={(v) => s.updateConfig({ controlPort: v })}
              />
            </View>
            <View class="flex-1">
              <Field
                testID="input-data-port"
                label={s.t("settings.mesh.dataPort")}
                value={s.config().dataPort}
                placeholder="32400"
                mono
                onChange={(v) => s.updateConfig({ dataPort: v })}
              />
            </View>
          </View>

          <View class="gap-3 border-t border-border pt-3">
            <SwitchControl
              testID="switch-ephemeral"
              label={s.t("settings.mesh.ephemeral")}
              description={s.t("settings.mesh.ephemeralDesc")}
              checked={s.config().ephemeral}
              onChange={(checked) => s.updateConfig({ ephemeral: checked })}
            />
            <SwitchControl
              testID="switch-no-vhci"
              label={s.t("settings.mesh.noVhci")}
              description={s.t("settings.mesh.noVhciDesc")}
              checked={s.config().noVhci}
              onChange={(checked) => s.updateConfig({ noVhci: checked })}
            />
          </View>
        </View>
      </Card>

      {/* Card 2: Runtime & CLI Backend Paths */}
      <Card
        title={s.t("settings.runtime.title")}
        subtitle={s.t("settings.runtime.sub")}
      >
        <View class="flex-row gap-3">
          <View class="flex-1">
            <Field
              testID="input-cli-path"
              label={s.t("settings.runtime.cliPath")}
              value={s.config().cliPath}
              placeholder={s.t("settings.runtime.cliPathPlaceholder")}
              helper={
                s.resolvedBinary()
                  ? s.t("settings.runtime.cliPathActive", { bin: s.resolvedBinary()! })
                  : s.t("settings.runtime.cliPathAuto")
              }
              mono
              onChange={(v) => s.updateConfig({ cliPath: v })}
            />
          </View>
          <View class="flex-1">
            <Field
              testID="input-ipc-endpoint"
              label={s.t("settings.runtime.ipcEndpoint")}
              value={s.config().ipcEndpoint}
              placeholder={s.t("settings.runtime.ipcPlaceholder")}
              helper={s.t("settings.runtime.ipcHint")}
              mono
              onChange={(v) => s.updateConfig({ ipcEndpoint: v })}
            />
          </View>
        </View>
      </Card>

      {/* Card 3: Appearance & Language */}
      <Card
        title={s.t("settings.appearance.title")}
        subtitle={s.t("settings.appearance.sub")}
      >
        <View class="flex-row gap-4">
          <View class="flex-1 gap-1.5">
            <Text class="text-xs font-medium text-foreground">
              {s.t("settings.appearance.language")}
            </Text>
            <View class="flex-row gap-1.5 rounded-xl bg-secondary p-1">
              <SegmentedOption
                testID="lang-zh-CN"
                label={s.t("lang.zhCN")}
                icon="languages"
                selected={s.locale() === "zh-CN"}
                onPress={() => setLang("zh-CN")}
              />
              <SegmentedOption
                testID="lang-en-US"
                label={s.t("lang.enUS")}
                icon="languages"
                selected={s.locale() === "en-US"}
                onPress={() => setLang("en-US")}
              />
            </View>
          </View>

          <View class="flex-1 gap-1.5">
            <Text class="text-xs font-medium text-foreground">
              {s.t("settings.appearance.theme")}
            </Text>
            <View class="flex-row gap-1.5 rounded-xl bg-secondary p-1">
              <SegmentedOption
                testID="settings-theme-system"
                label={s.t("theme.systemFull")}
                icon="monitor"
                selected={s.themePref() === "system"}
                onPress={() => setTheme("system")}
              />
              <SegmentedOption
                testID="settings-theme-light"
                label={s.t("theme.light")}
                icon="sun"
                selected={s.themePref() === "light"}
                onPress={() => setTheme("light")}
              />
              <SegmentedOption
                testID="settings-theme-dark"
                label={s.t("theme.dark")}
                icon="moon"
                selected={s.themePref() === "dark"}
                onPress={() => setTheme("dark")}
              />
            </View>
          </View>
        </View>
      </Card>

      {/* Card 4: Reset Defaults */}
      <Card
        title={s.t("settings.reset.title")}
        subtitle={s.t("settings.reset.sub")}
        right={
          <ActionButton
            testID="settings-reset-btn"
            label={s.t("settings.reset.btn")}
            icon="rotate-ccw"
            variant="outline"
            size="sm"
            onPress={() => s.resetPreferences()}
          />
        }
      />
    </Scroll>
  );
}
