import { Alias as ImportedBook, Job, library } from "./models";
export function read(b: ImportedBook, job: Job) {
  "😀"; b.status = "reading";
  job.status = "reading";
  library.book.status = "reading";
  const contextual: ImportedBook = { status: "reading" };
  return contextual;
}
export function unresolved(value: any) {
  value.status = "reading";
}
export function shadow(job: ImportedBook) {
  job.status = "reading";
}
