export const invoke = <T>(
  command: string,
  args?: Record<string, unknown>,
): Promise<T> =>
  window.__TAURI__
    ? window.__TAURI__.core.invoke(command, args)
    : Promise.reject(Error("Open this page in marco desktop."));
