import { Text, View, type JSX } from "nsh";
import { Icon, type IconName } from "./Icon";

export function EmptyState(props: {
  icon: IconName;
  title: string;
  description: string;
  actions?: JSX.Element;
}) {
  return (
    <View class="items-center justify-center gap-3 rounded-xl border border-border bg-card px-6 py-10">
      <View class="h-11 w-11 items-center justify-center rounded-xl bg-secondary">
        <Icon name={props.icon} size={22} color="muted-foreground" />
      </View>
      <View class="max-w-[440px] items-center gap-1">
        <Text class="text-center text-sm font-semibold text-foreground">{props.title}</Text>
        <Text class="text-center text-xs leading-5 text-muted-foreground">
          {props.description}
        </Text>
      </View>
      <If when={props.actions}>
        <View class="flex-row items-center gap-2 pt-1">{props.actions}</View>
      </If>
    </View>
  );
}
