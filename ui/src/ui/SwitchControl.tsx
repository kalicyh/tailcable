import { Text, View } from "nsh";
import { Switch } from "nsh/base";

export function SwitchControl(props: {
  label: string;
  description?: string;
  checked: boolean;
  disabled?: boolean;
  testID?: string;
  onChange: (checked: boolean) => void;
}) {
  return (
    <View class="flex-row items-center justify-between gap-3">
      <View class="flex-1 gap-0.5">
        <Text class="text-sm font-medium text-foreground">{props.label}</Text>
        <If when={props.description}>
          {(desc) => <Text class="text-xs text-muted-foreground">{desc()}</Text>}
        </If>
      </View>
      <Switch
        testID={props.testID}
        accessibilityLabel={props.label}
        checked={props.checked}
        disabled={props.disabled}
        onChange={({ checked }) => props.onChange(checked)}
        trackClass="h-5 w-9 rounded-full bg-input p-0.5 transition-colors checked:bg-primary disabled:opacity-45"
        thumbClass="h-4 w-4 rounded-full bg-card transition-transform checked:translate-x-4"
      />
    </View>
  );
}
