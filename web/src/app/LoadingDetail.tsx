import type { ReactNode } from "react";
import { Loading } from "../components/Loading";

export function LoadingDetail({
  header,
  label,
}: {
  readonly header: ReactNode;
  readonly label: string;
}) {
  return (
    <>
      {header}
      <Loading label={label} />
    </>
  );
}
