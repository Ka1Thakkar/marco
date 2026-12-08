export const storage = {
  get<T>(key: string, fallback: T): T {
    try {
      const raw = localStorage.getItem("marco-" + key);
      return raw ? (JSON.parse(raw) as T) : fallback;
    } catch {
      return fallback;
    }
  },
  set<T>(key: string, value: T): void {
    try {
      localStorage.setItem("marco-" + key, JSON.stringify(value));
    } catch {
      /* Storage can be disabled by the host. */
    }
  },
};
