import { create } from "zustand";

export type UploadState = {
  phase: "idle" | "uploading" | "done" | "failed";
  progress: number;
  error?: string;
};

export const useUpload = create<UploadState & { start: (file: File) => Promise<void>; reset: () => void }>()((set) => ({
  phase: "idle",
  progress: 0,
  start: async (file) => {
    set({ phase: "uploading", progress: 0 });
    try {
      await send(file, (progress) => set((s) => ({ ...s, progress })));
      set({ phase: "done", progress: 1 });
    } catch (error) {
      set({ phase: "failed", progress: 0, error: String(error) });
    }
  },
  reset: () => set({ phase: "idle", progress: 0 }),
}));

declare function send(file: File, onProgress: (p: number) => void): Promise<void>;
