import { Mark } from "./Icon";
import { type ReactNode } from "react";
export function BootScreen({
  title,
  children,
  open,
}: {
  title: string;
  children: ReactNode;
  open: () => void;
}) {
  return (
    <div className="boot">
      <div className="in">
        <Mark />
        <h1>{title}</h1>
        {children}
        <button className="btn line" data-openws onClick={open}>
          Open folder…
        </button>
      </div>
    </div>
  );
}
export function ErrorScreen({
  message,
  open,
  children,
}: {
  message: string;
  open: () => void;
  children?: ReactNode;
}) {
  return (
    <BootScreen title="Could not index the workspace" open={open}>
      <div className="err">{message}</div>
      {children}
    </BootScreen>
  );
}
export function BusyToast({ text }: { text: string | null }) {
  return text ? (
    <div className="busy" role="status">
      {text}
    </div>
  ) : null;
}
