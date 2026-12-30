import { cleanup, ErrorBoundary, mount, Text, View } from "nsh";
import { Window } from "nsh/desktop";
import { createAppStore, type AppStore, type CreateStoreOptions } from "./src/lib/store";
import { Banner } from "./src/ui/Banner";
import { ActionButton } from "./src/ui/Button";
import { DoctorView } from "./src/views/DoctorView";
import { HeaderBar } from "./src/views/HeaderBar";
import { LocalUsbView } from "./src/views/LocalUsbView";
import { RemoteUsbView } from "./src/views/RemoteUsbView";
import { SettingsView } from "./src/views/SettingsView";
import { Sidebar } from "./src/views/Sidebar";
import { TopologyView } from "./src/views/TopologyView";

export function TailCableApp(props: { store?: AppStore; storeOptions?: CreateStoreOptions }) {
  const store = props.store ?? createAppStore(props.storeOptions);

  if (!props.store) {
    void store.init();
    cleanup(() => store.dispose());
  }

  return (
    <View class="flex-1 flex-row bg-background">
      <Sidebar store={store} />

      <View class="flex-1 bg-background">
        <HeaderBar store={store} />

        {/* Global Contextual Banners (Login URL, CLI Notices, Toasts) */}
        <If
          when={
            Boolean(store.authUrl()) ||
            Boolean(store.lastError()) ||
            Boolean(store.toast())
          }
        >
          <View class="gap-2 border-b border-border bg-background px-6 py-3">
            {/* Interactive Tailnet Login Banner */}
            <If when={store.authUrl()}>
              {(url) => (
                <Banner
                  testID="interactive-login-banner"
                  tone="info"
                  icon="external-link"
                  title={store.t("banner.login.title")}
                  message={store.t("banner.login.msg", { url: url() })}
                  actions={
                    <View class="flex-row gap-2">
                      <ActionButton
                        testID="open-login-url-btn"
                        label={store.t("action.openLoginUrl")}
                        icon="external-link"
                        variant="primary"
                        size="sm"
                        onPress={() => void store.openLoginUrl(url())}
                      />
                      <ActionButton
                        label={store.t("action.copyUrl")}
                        icon="copy"
                        variant="outline"
                        size="sm"
                        onPress={() =>
                          void store.copyText(url(), store.t("toast.copiedLoginUrl"))
                        }
                      />
                    </View>
                  }
                />
              )}
            </If>

            {/* CLI / Bridge Error Banner */}
            <If when={store.lastError()}>
              {(err) => (
                <Banner
                  testID="bridge-error-banner"
                  tone="danger"
                  title={store.t("banner.cliError.title")}
                  message={err()}
                  actions={
                    <ActionButton
                      label={store.t("action.openSettings")}
                      icon="settings"
                      variant="outline"
                      size="sm"
                      onPress={() => store.activeTab.set("settings")}
                    />
                  }
                />
              )}
            </If>

            {/* Action Feedback Toast */}
            <If when={store.toast()}>
              {(notice) => (
                <Banner
                  testID="action-toast"
                  tone={notice().tone}
                  title={notice().message}
                  actions={
                    <ActionButton
                      label={store.t("action.dismiss")}
                      variant="ghost"
                      size="sm"
                      onPress={() => store.dismissToast()}
                    />
                  }
                />
              )}
            </If>
          </View>
        </If>

        {/* Main Workspace Route */}
        <ErrorBoundary
          fallback={(error, reset) => (
            <View class="flex-1 items-center justify-center gap-3 p-8">
              <Text class="text-base font-semibold text-foreground">
                {store.t("banner.errorBoundary.title")}
              </Text>
              <Text class="font-mono text-xs text-muted-foreground">
                {error instanceof Error ? error.message : String(error)}
              </Text>
              <ActionButton
                label={store.t("action.reload")}
                variant="primary"
                size="sm"
                onPress={reset}
              />
            </View>
          )}
        >
          <View class="flex-1">
            <If when={store.activeTab() === "topology"}>
              <TopologyView store={store} />
            </If>
            <If when={store.activeTab() === "local"}>
              <LocalUsbView store={store} />
            </If>
            <If when={store.activeTab() === "remote"}>
              <RemoteUsbView store={store} />
            </If>
            <If when={store.activeTab() === "doctor"}>
              <DoctorView store={store} />
            </If>
            <If when={store.activeTab() === "settings"}>
              <SettingsView store={store} />
            </If>
          </View>
        </ErrorBoundary>
      </View>
    </View>
  );
}

mount(() => (
  <Window
    id="main"
    title="TailCable"
    defaultSize={{ width: 1180, height: 760 }}
    minSize={{ width: 920, height: 600 }}
  >
    <TailCableApp />
  </Window>
));
