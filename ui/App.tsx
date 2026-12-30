import { cleanup, ErrorBoundary, mount, Text, View } from "nsh";
import { Window } from "nsh/desktop";
import { createAppStore, type AppStore, type CreateStoreOptions } from "./src/lib/store";
import { Banner } from "./src/ui/Banner";
import { ActionButton } from "./src/ui/Button";
import { DoctorView } from "./src/views/DoctorView";
import { HeaderBar } from "./src/views/HeaderBar";
import { LocalUsbView } from "./src/views/LocalUsbView";
import { OverviewView } from "./src/views/OverviewView";
import { RemoteUsbView } from "./src/views/RemoteUsbView";
import { Sidebar } from "./src/views/Sidebar";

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

        {/* Global Contextual Banners (Login URL, Demo Mode, Errors, Toasts) */}
        <If
          when={
            Boolean(store.authUrl()) ||
            store.demoMode() ||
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
                  title="Tailnet Interactive Login Required"
                  message={`Authenticate this node in your browser: ${url()}`}
                  actions={
                    <View class="flex-row gap-2">
                      <ActionButton
                        testID="open-login-url-btn"
                        label="Open Login URL"
                        icon="external-link"
                        variant="primary"
                        size="sm"
                        onPress={() => void store.openLoginUrl(url())}
                      />
                      <ActionButton
                        label="Copy URL"
                        icon="copy"
                        variant="outline"
                        size="sm"
                        onPress={() => void store.copyText(url(), "Copied login URL")}
                      />
                    </View>
                  }
                />
              )}
            </If>

            {/* Demo Preview Indicator */}
            <If when={store.demoMode()}>
              <Banner
                testID="demo-mode-banner"
                tone="info"
                icon="zap"
                title="Interactive Demo Preview Active"
                message="Showing realistic USB hardware, Direct P2P & DERP Relay peers, and sticky re-enumeration states. Turn off Demo Preview to control your live local `tailcable` daemon."
                actions={
                  <ActionButton
                    label="Switch to Live"
                    variant="outline"
                    size="sm"
                    onPress={() => store.setDemoMode(false)}
                  />
                }
              />
            </If>

            {/* CLI / Bridge Error Banner */}
            <If when={!store.demoMode() ? store.lastError() : null}>
              {(err) => (
                <Banner
                  testID="bridge-error-banner"
                  tone="danger"
                  title="TailCable CLI Notice"
                  message={err()}
                  actions={
                    <ActionButton
                      label="Open Preview"
                      icon="zap"
                      variant="outline"
                      size="sm"
                      onPress={() => store.setDemoMode(true)}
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
                      label="Dismiss"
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
                Something went wrong rendering this screen
              </Text>
              <Text class="font-mono text-xs text-muted-foreground">
                {error instanceof Error ? error.message : String(error)}
              </Text>
              <ActionButton label="Reload View" variant="primary" size="sm" onPress={reset} />
            </View>
          )}
        >
          <View class="flex-1">
            <If when={store.activeTab() === "overview"}>
              <OverviewView store={store} />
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
    defaultSize={{ width: 1140, height: 760 }}
    minSize={{ width: 880, height: 580 }}
  >
    <TailCableApp />
  </Window>
));
