import { Text, View } from "nsh";
import type { BadgeTone } from "../lib/types";

function pillClass(tone: BadgeTone): string {
  switch (tone) {
    case "success":
      return "bg-success-surface border border-success/25";
    case "warning":
      return "bg-warning-surface border border-warning/30";
    case "danger":
      return "bg-danger-surface border border-destructive/30";
    case "info":
      return "bg-info-surface border border-info/25";
    default:
      return "bg-secondary border border-border";
  }
}

function labelClass(tone: BadgeTone): string {
  switch (tone) {
    case "success":
      return "text-success-text";
    case "warning":
      return "text-warning-text";
    case "danger":
      return "text-danger-text";
    case "info":
      return "text-info-text";
    default:
      return "text-muted-foreground";
  }
}

function dotClass(tone: BadgeTone): string {
  switch (tone) {
    case "success":
      return "bg-success";
    case "warning":
      return "bg-warning";
    case "danger":
      return "bg-destructive";
    case "info":
      return "bg-info";
    default:
      return "bg-muted-foreground";
  }
}

export function Badge(props: {
  label: string;
  tone?: BadgeTone;
  dot?: boolean;
  mono?: boolean;
}) {
  const tone = () => props.tone ?? "neutral";
  return (
    <View class={`flex-row items-center gap-1.5 rounded-full px-2.5 py-0.5 ${pillClass(tone())}`}>
      <If when={props.dot}>
        <View class={`h-1.5 w-1.5 rounded-full ${dotClass(tone())}`} />
      </If>
      <Text
        class={`text-xs font-medium ${props.mono ? "font-mono" : ""} ${labelClass(tone())}`}
      >
        {props.label}
      </Text>
    </View>
  );
}
