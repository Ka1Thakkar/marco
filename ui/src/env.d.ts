/// <reference types="vite/client" />
interface Window {
  __TAURI__?: {
    core: {
      invoke<T = unknown>(
        command: string,
        args?: Record<string, unknown>,
      ): Promise<T>;
    };
    event?: {
      listen<T>(
        event: string,
        handler: (e: { payload: T }) => void,
      ): Promise<() => void>;
    };
    dialog: {
      open(options: {
        directory: boolean;
        multiple: boolean;
        title: string;
      }): Promise<string | null>;
    };
  };
}
