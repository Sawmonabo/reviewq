import type { ReactNode } from "react";
import { ModalFrame, type DialogProps } from "./ModalFrame";

export function Modal({
  children,
  footer,
  ...dialog
}: DialogProps & { readonly footer?: ReactNode }) {
  return (
    <ModalFrame {...dialog}>
      <div className="modal-body">{children}</div>
      {footer && <footer>{footer}</footer>}
    </ModalFrame>
  );
}
