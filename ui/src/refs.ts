export interface Ref {
  id: string;
  name: string;
  detail: string;
}
export function filterRefs<T extends Ref>(refs: T[], query: string): T[] {
  const q = query.trim().toLowerCase();
  return refs.filter((ref) =>
    `${ref.name} ${ref.detail}`.toLowerCase().includes(q),
  );
}
