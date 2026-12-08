export interface Book { status: "idle" | "reading" }
export interface Job { status: "queued" | "reading" }
export type Alias = Book;
export const library: { book: Alias } = { book: { status: "idle" } };
