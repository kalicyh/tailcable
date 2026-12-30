import { Text, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { Icon, type IconColorToken, type IconName } from "./Icon";

export type ButtonVariant = "primary" | "secondary" | "outline" | "ghost" | "danger" | "success";
export type ButtonSize = "sm" | "md";

function containerClasses(variant: ButtonVariant, size: ButtonSize): string {
  const sizeCls =
    size === "sm" ? "h-8 px-3 rounded-lg gap-1.5" : "h-9 px-3.5 rounded-lg gap-2";

  switch (variant) {
    case "primary":
      return `flex-row items-center justify-center bg-primary hover:bg-primary/90 active:bg-primary/80 disabled:opacity-45 transition-colors ${sizeCls}`;
    case "success":
      return `flex-row items-center justify-center bg-success hover:bg-success/90 active:bg-success/80 disabled:opacity-45 transition-colors ${sizeCls}`;
    case "danger":
      return `flex-row items-center justify-center bg-destructive hover:bg-destructive/90 active:bg-destructive/80 disabled:opacity-45 transition-colors ${sizeCls}`;
    case "secondary":
      return `flex-row items-center justify-center bg-secondary hover:bg-accent active:bg-accent/80 disabled:opacity-45 transition-colors ${sizeCls}`;
    case "outline":
      return `flex-row items-center justify-center border border-border bg-card hover:bg-secondary active:bg-accent disabled:opacity-45 transition-colors ${sizeCls}`;
    case "ghost":
      return `flex-row items-center justify-center bg-transparent hover:bg-secondary active:bg-accent disabled:opacity-45 transition-colors ${sizeCls}`;
  }
}

function textClasses(variant: ButtonVariant, size: ButtonSize): string {
  const sizeCls = size === "sm" ? "text-xs font-medium" : "text-sm font-medium";
  switch (variant) {
    case "primary":
      return `${sizeCls} text-primary-foreground`;
    case "success":
      return `${sizeCls} text-success-foreground`;
    case "danger":
      return `${sizeCls} text-destructive-foreground`;
    case "secondary":
      return `${sizeCls} text-secondary-foreground`;
    case "outline":
    case "ghost":
      return `${sizeCls} text-foreground`;
  }
}

function iconColorFor(variant: ButtonVariant): IconColorToken {
  switch (variant) {
    case "primary":
      return "primary-foreground";
    case "success":
      return "primary-foreground";
    case "danger":
      return "destructive-foreground";
    case "secondary":
      return "secondary-foreground";
    case "outline":
    case "ghost":
      return "foreground";
  }
}

export function ActionButton(props: {
  label: string;
  onPress: () => void;
  variant?: ButtonVariant;
  size?: ButtonSize;
  icon?: IconName;
  disabled?: boolean;
  busy?: boolean;
  testID?: string;
  accessibilityLabel?: string;
  class?: string;
}) {
  const variant = () => props.variant ?? "secondary";
  const size = () => props.size ?? "md";

  return (
    <BaseButton
      testID={props.testID}
      accessibilityLabel={props.accessibilityLabel ?? props.label}
      disabled={props.disabled || props.busy}
      busy={props.busy}
      onPress={props.onPress}
      class={`${containerClasses(variant(), size())} ${props.class ?? ""}`}
    >
      <If when={props.icon}>
        {(name) => (
          <View>
            <Icon name={name()} size={size() === "sm" ? 13 : 15} color={iconColorFor(variant())} />
          </View>
        )}
      </If>
      <Text class={textClasses(variant(), size())}>{props.busy ? `${props.label}...` : props.label}</Text>
    </BaseButton>
  );
}
