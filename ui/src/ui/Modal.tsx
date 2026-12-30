import { Text, View, type JSX } from "nsh";
import { Dialog } from "nsh/base";

export function Modal(props: {
  open: boolean;
  title: string;
  subtitle?: string;
  onClose: () => void;
  footer?: JSX.Element;
  children?: JSX.Element;
  testID?: string;
}) {
  return (
    <Dialog
      testID={props.testID}
      open={props.open}
      animation="fade"
      accessibilityLabel={props.title}
      onOpenChange={({ open }) => {
        if (!open) props.onClose();
      }}
      backdropClass="bg-foreground/30"
      class="flex-1 items-center justify-center p-6"
    >
      <View class="w-[500px] max-w-full rounded-2xl border border-border bg-card p-5 gap-4 shadow-xl">
        <View class="gap-1">
          <Text role="header" class="text-base font-semibold text-card-foreground">
            {props.title}
          </Text>
          <If when={props.subtitle}>
            {(sub) => <Text class="text-xs leading-5 text-muted-foreground">{sub()}</Text>}
          </If>
        </View>
        <View class="gap-3">{props.children}</View>
        <If when={props.footer}>
          <View class="flex-row items-center justify-end gap-2 border-t border-border pt-3">
            {props.footer}
          </View>
        </If>
      </View>
    </Dialog>
  );
}
