import { Text, View } from "nsh";
import { Input } from "nsh/base";

export function Field(props: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  helper?: string;
  masked?: boolean;
  mono?: boolean;
  disabled?: boolean;
  testID?: string;
}) {
  return (
    <View class="gap-1.5">
      <Text class="text-xs font-medium text-foreground">{props.label}</Text>
      <Input
        testID={props.testID}
        value={props.value}
        placeholder={props.placeholder}
        masked={props.masked}
        readonly={props.disabled}
        onChange={({ value }) => props.onChange(value)}
        class={`h-9 rounded-lg border border-input bg-background px-3 text-sm text-foreground placeholder:text-muted-foreground focus:border-ring ${props.mono ? "font-mono" : ""}`}
      />
      <If when={props.helper}>
        {(hint) => <Text class="text-xs text-muted-foreground">{hint()}</Text>}
      </If>
    </View>
  );
}
