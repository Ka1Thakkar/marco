/// <reference types="vite/client" />
interface Window {
  __TAURI__?: {
    core: {
      invoke<T = unknown>(
        command: string,
        args?: Record<string, unknown>,
      ): Promise<T>;
    };
    window: {
      getCurrentWindow(): { isFullscreen(): Promise<boolean> };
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
