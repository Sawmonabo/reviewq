import * as Menu from "@radix-ui/react-dropdown-menu";
import { Fragment } from "react";
import type { ComponentProps, CSSProperties, ReactNode, Ref } from "react";

type Item = {
  readonly label: string;
  /** The item's name for a screen reader, when its label alone does not say what it acts on. */
  readonly name?: string;
  readonly run?: () => void;
  readonly href?: string;
  readonly target?: string;
  readonly rel?: string;
  readonly disabled?: boolean;
  readonly separatorBefore?: boolean;
  readonly trailing?: ReactNode;
};

export function ActionMenu({
  label,
  trigger,
  items,
  contentClassName,
  triggerRef,
  triggerClassName = "menu-trigger",
  triggerStyle,
  open,
  onOpenChange,
  container,
  placement,
}: {
  readonly label: string;
  readonly trigger: ReactNode;
  readonly items: readonly Item[];
  readonly contentClassName?: string;
  readonly triggerRef?: Ref<HTMLButtonElement>;
  /** The trigger's look in place of the icon button's, such as a whole row that opens it. */
  readonly triggerClassName?: string;
  readonly triggerStyle?: CSSProperties | undefined;
  /** Opens the menu from outside, such as from a right-click. */
  readonly open?: boolean;
  readonly onOpenChange?: (open: boolean) => void;
  /** Where the menu mounts: one in a modal dialog mounts inside it to show above it. */
  readonly container?: HTMLElement | undefined;
  /** Where the menu sits against its trigger, and what it stays inside. */
  readonly placement?: Pick<
    ComponentProps<typeof Menu.Content>,
    "align" | "alignOffset" | "sideOffset" | "collisionBoundary" | "onCloseAutoFocus"
  >;
}) {
  return (
    <Menu.Root
      {...(open === undefined ? {} : { open })}
      {...(onOpenChange ? { onOpenChange } : {})}
    >
      <Menu.Trigger asChild>
        <button
          type="button"
          className={triggerClassName}
          style={triggerStyle}
          aria-label={label}
          ref={triggerRef}
        >
          {trigger}
        </button>
      </Menu.Trigger>
      <Menu.Portal {...(container ? { container } : {})}>
        <Menu.Content
          className={contentClassName ? `action-menu ${contentClassName}` : "action-menu"}
          align="end"
          sideOffset={6}
          collisionPadding={12}
          {...placement}
        >
          {items.map((item) => (
            <Fragment key={item.label}>
              {item.separatorBefore && <Menu.Separator />}
              {item.href && !item.disabled ? (
                <Menu.Item asChild onSelect={item.run}>
                  <a href={item.href} target={item.target} rel={item.rel}>
                    {item.label}
                    {item.trailing}
                  </a>
                </Menu.Item>
              ) : (
                <Menu.Item
                  disabled={item.disabled ?? false}
                  onSelect={item.run}
                  aria-label={item.name}
                >
                  {item.label}
                  {item.trailing}
                </Menu.Item>
              )}
            </Fragment>
          ))}
        </Menu.Content>
      </Menu.Portal>
    </Menu.Root>
  );
}
