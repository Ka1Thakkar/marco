/// <reference types="vite/client" />
interface Window {
  __TAURI__?: {
    core: { invoke(command: string, args?: Record<string, unknown>): Promise<any> };
    dialog: { open(options: { directory: boolean; multiple: boolean; title: string }): Promise<string | null> };
  };
}
