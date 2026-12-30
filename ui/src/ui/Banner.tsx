import { Text, View, type JSX } from "nsh";
import type { BadgeTone } from "../lib/types";
import { Icon, type IconColorToken, type IconName } from "./Icon";

function surfaceClass(tone: BadgeTone): string {
  switch (tone) {
    case "warning":
      return "bg-warning-surface border border-warning/40";
    case "danger":
      return "bg-danger-surface border border-destructive/40";
    case "success":
      return "bg-success-surface border border-success/35";
    case "info":
      return "bg-info-surface border border-info/35";
    default:
      return "bg-secondary border border-border";
  }
}

function titleColor(tone: BadgeTone): string {
  switch (tone) {
    case "warning":
      return "text-warning-text";
    case "danger":
      return "text-danger-text";
    case "success":
      return "text-success-text";
    case "info":
      return "text-info-text";
    default:
      return "text-foreground";
  }
}

function iconFor(tone: BadgeTone): { name: IconName; color: IconColorToken } {
  switch (tone) {
    case "warning":
      return { name: "alert-triangle", color: "warning-text" };
    case "danger":
      return { name: "x-circle", color: "danger-text" };
    case "success":
      return { name: "check-circle", color: "success-text" };
    case "info":
      return { name: "zap", color: "info-text" };
    default:
      return { name: "activity", color: "muted-foreground" };
  }
}

export function Banner(props: {
  tone: BadgeTone;
  title: string;
  message?: string;
  icon?: IconName;
  actions?: JSX.Element;
  testID?: string;
}) {
  const iconSpec = () => iconFor(props.tone);

  return (
    <View
      testID={props.testID}
      class={`flex-row items-start justify-between gap-3 rounded-xl px-4 py-3 ${surfaceClass(props.tone)}`}
    >
      <View class="flex-1 flex-row items-start gap-2.5">
        <View class="pt-0.5">
          <Icon name={props.icon ?? iconSpec().name} size={16} color={iconSpec().color} />
        </View>
        <View class="flex-1 gap-0.5">
          <Text class={`text-sm font-semibold ${titleColor(props.tone)}`}>{props.title}</Text>
          <If when={props.message}>
            {(msg) => <Text class={`text-xs leading-5 ${titleColor(props.tone)}`}>{msg()}</Text>}
          </If>
        </View>
      </View>
      <If when={props.actions}>
        <View class="flex-row items-center gap-2">{props.actions}</View>
      </If>
    </View>
  );
}
