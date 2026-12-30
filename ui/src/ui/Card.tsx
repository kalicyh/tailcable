import { Text, View, type JSX } from "nsh";

export function Card(props: {
  title?: string;
  subtitle?: string;
  right?: JSX.Element;
  class?: string;
  children?: JSX.Element;
}) {
  return (
    <View
      class={`rounded-xl border border-border bg-card p-4 gap-3 ${props.class ?? ""}`}
    >
      <If when={props.title || props.right}>
        <View class="flex-row items-center justify-between gap-3">
          <View class="flex-1 gap-0.5">
            <If when={props.title}>
              {(title) => (
                <Text role="header" class="text-sm font-semibold text-card-foreground">
                  {title()}
                </Text>
              )}
            </If>
            <If when={props.subtitle}>
              {(sub) => <Text class="text-xs text-muted-foreground">{sub()}</Text>}
            </If>
          </View>
          {props.right}
        </View>
      </If>
      {props.children}
    </View>
  );
}
