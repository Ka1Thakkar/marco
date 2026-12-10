import { useEffect, useState } from "react";

type Result = { id: string; title: string };
type Search =
  | { status: "empty" }
  | { status: "searching"; query: string }
  | { status: "found"; query: string; results: Result[] }
  | { status: "failed"; query: string; message: string };

export function SearchBox({ query }: { query: string }) {
  const [search, setSearch] = useState<Search>({ status: "empty" });
  useEffect(() => {
    if (!query) {
      setSearch({ status: "empty" });
      return;
    }
    setSearch({ status: "searching", query });
    fetchResults(query).then(
      (results) => setSearch({ status: "found", query, results }),
      (error) => setSearch({ status: "failed", query, message: String(error) }),
    );
  }, [query]);
  return <output>{search.status}</output>;
}

declare function fetchResults(q: string): Promise<Result[]>;
