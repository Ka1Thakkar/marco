use marco_graph::{Confidence, FromSource, Graph, MachineKind, StateMachine, WriteKind};
use serde_json::json;

use crate::index_sources;

fn machine<'a>(g: &'a Graph, name: &str) -> &'a StateMachine {
    g.state_machines.iter().find(|m| m.name == name).unwrap_or_else(|| panic!("no machine {name}"))
}

fn values(m: &StateMachine) -> Vec<&str> {
    m.states.iter().map(|s| s.value.as_str()).collect()
}

fn initial(m: &StateMachine) -> Vec<&str> {
    m.states.iter().filter(|s| s.initial).map(|s| s.value.as_str()).collect()
}

fn updates(m: &StateMachine) -> Vec<&marco_graph::Transition> {
    m.transitions.iter().filter(|t| t.kind == WriteKind::Update).collect()
}

#[test]
fn convex_guard_narrows_prior_state() {
    let schema = r#"
        export const tables = { conflicts: defineTable({ status: v.union(v.literal("pending"), v.literal("kept"), v.literal("accepted")) }) };
    "#;
    let code = r#"
        export const open = mutation({ args: {}, handler: async (ctx) => { await ctx.db.insert("conflicts", { status: "pending" }); } });
        export const resolve = mutation({ args: { id: v.id("conflicts"), keep: v.boolean() }, handler: async (ctx, args) => {
            const c = await ctx.db.get(args.id);
            if (!c || c.status !== "pending") throw new Error("gone");
            await ctx.db.patch(c._id, { status: args.keep ? "kept" : "accepted" });
        } });
    "#;
    let g = index_sources(&[("schema.ts", schema), ("conflicts.ts", code)], &["convex"]).unwrap();
    let m = machine(&g, "conflicts.status");
    assert!(m.lifecycle);
    assert_eq!(initial(m), vec!["pending"]);
    let update = updates(m)[0];
    assert_eq!(update.from, vec!["pending"]);
    assert_eq!(update.to, vec!["accepted", "kept"]);
    assert_eq!(update.from_source, FromSource::Guard);
    assert_eq!(update.trigger, "mutation:resolve > handler");
    assert_eq!(update.provenance.confidence, Confidence::High);
    assert_eq!(update.provenance.rule.as_deref(), Some("convex/patch"));
    let sh = &m.shapes[0];
    assert_eq!(sh.owner, "conflicts");
    assert_eq!(sh.examples["*"], json!({ "status": "pending" }));
    assert_eq!(sh.schema["properties"]["status"]["enum"], json!(["pending", "kept", "accepted"]));
    // "kept" and "accepted" are written; every state is reachable.
    assert!(m.states.iter().all(|s| !s.never_written));
    assert!(m.states.iter().find(|s| s.value == "kept").unwrap().terminal_candidate);
}

#[test]
fn shorthand_properties_write_the_const_they_name() {
    let schema = r#"
        export const tables = { members: defineTable({ role: v.union(v.literal("owner"), v.literal("editor"), v.literal("viewer")) }) };
    "#;
    let code = r#"
        export const join = mutation({ args: { role: v.optional(v.union(v.literal("editor"), v.literal("viewer"))) }, handler: async (ctx, args) => {
            const role = args.role ?? "viewer";
            await ctx.db.insert("members", { role, createdAt: 1 });
        } });
        export const promote = mutation({ args: { id: v.id("members") }, handler: async (ctx, args) => {
            const role = "owner";
            { const role = "viewer"; }
            const later = () => { const role = "editor"; return role; };
            await ctx.db.patch(args.id, { role });
        } });
    "#;
    let g = index_sources(&[("schema.ts", schema), ("members.ts", code)], &["convex"]).unwrap();
    let m = machine(&g, "members.role");
    let join = m.transitions.iter().find(|t| t.trigger == "mutation:join > handler").expect("the shorthand insert");
    assert!(join.to.contains(&"viewer".to_string()), "the const's fallback: {:?}", join.to);
    let promote = m.transitions.iter().find(|t| t.trigger == "mutation:promote > handler").expect("the shorthand patch");
    assert_eq!(promote.to, vec!["owner".to_string()]);
}

#[test]
fn narrower_arg_validators_give_the_values_written() {
    let schema = r#"
        export const tables = {
            notes: defineTable({ origin: v.union(v.literal("reader"), v.literal("import"), v.literal("ai")) }),
            books: defineTable({ origin: v.union(v.literal("import"), v.literal("ai")) }),
        };
    "#;
    let contracts = r#"
        export const baseArgs = { text: v.string() };
        export const internalArgs = { ...baseArgs, noteOrigin: v.optional(v.union(v.literal("reader"), v.literal("import"))) };
    "#;
    let code = r#"
        import { internalArgs } from "./contracts";
        export const create = internalMutation({ args: internalArgs, handler: async (ctx, args) => {
            await ctx.db.insert("notes", { origin: args.noteOrigin ?? "reader" });
        } });
        async function retag(ctx: MutationCtx, current: DocumentByName<DataModel, "notes"> | null, origin: string) {
            if (current) await ctx.db.patch(current._id, { origin: "ai" });
        }
        async function other(ctx: MutationCtx, current: Doc<"notes">) {
            await ctx.db.patch(current.bookId, { origin: "import" });
        }
        async function nested(ctx: MutationCtx, x: { _id: Id<"books">; note: Doc<"notes"> }, y: MyDoc<"notes">) {
            await ctx.db.patch(x._id, { origin: "import" });
            await ctx.db.patch(y._id, { origin: "import" });
        }
        export const either = internalMutation({ args: internalArgs, handler: async (ctx, args) => {
            await ctx.db.insert("notes", { origin: args.noteOrigin || "reader" });
        } });
    "#;
    let g = index_sources(&[("schema.ts", schema), ("contracts.ts", contracts), ("notes.ts", code)], &["convex"]).unwrap();
    let m = machine(&g, "notes.origin");
    let create = m.transitions.iter().find(|t| t.trigger == "internalMutation:create > handler").expect("create");
    assert_eq!(create.to, vec!["reader".to_string(), "import".to_string()], "the argument's own values and the fallback");
    assert!(m.transitions.iter().any(|t| t.trigger == "retag" && t.to == vec!["ai".to_string()]), "a parameter typed as a notes document");
    for f in ["other", "nested"] {
        let ts: Vec<_> = m.transitions.iter().filter(|t| t.trigger == f).collect();
        assert!(
            !ts.is_empty() && ts.iter().all(|t| t.provenance.reason.as_deref().is_some_and(|r| r.starts_with("could belong"))),
            "{f}: another field's id, a nested Doc, or another generic names no table"
        );
    }
    let either = m.transitions.iter().find(|t| t.trigger == "internalMutation:either > handler").expect("either");
    assert_eq!(either.to, vec!["reader".to_string(), "import".to_string()], "`||` drops nothing here, nor adds the empty string");
}

#[test]
fn or_fallback_replaces_a_falsy_argument() {
    let code = r#"
        export const tables = { notes: defineTable({ origin: v.union(v.literal(""), v.literal("reader"), v.literal("import")) }) };
        export const create = mutation({ args: { origin: v.union(v.literal(""), v.literal("import")) }, handler: async (ctx, args) => {
            await ctx.db.insert("notes", { origin: args.origin || "reader" });
        } });
        export const keep = mutation({ args: { origin: v.union(v.literal(""), v.literal("import")) }, handler: async (ctx, args) => {
            await ctx.db.insert("notes", { origin: args.origin ?? "reader" });
        } });
    "#;
    let g = index_sources(&[("notes.ts", code)], &["convex"]).unwrap();
    let m = machine(&g, "notes.origin");
    let to = |trigger: &str| m.transitions.iter().find(|t| t.trigger == trigger).expect(trigger).to.clone();
    assert_eq!(to("mutation:create > handler"), vec!["reader".to_string(), "import".to_string()]);
    assert_eq!(to("mutation:keep > handler"), vec!["".to_string(), "reader".to_string(), "import".to_string()]);
}

#[test]
fn dynamic_write_typed_by_args_validator_excludes_self_loop() {
    let code = r#"
        const readingStatus = v.union(v.literal("unread"), v.literal("reading"), v.literal("finished"));
        export const tables = { books: defineTable({ status: readingStatus }) };
        export const setStatus = mutation({ args: { id: v.id("books"), status: readingStatus }, handler: async (ctx, args) => {
            const book = await ctx.db.get(args.id);
            if (book.status === args.status) return;
            await ctx.db.patch(book._id, { status: args.status });
        } });
    "#;
    let g = index_sources(&[("library.ts", code)], &["convex"]).unwrap();
    let t = &machine(&g, "readingStatus").transitions[0];
    // The validator limits the written value to the domain, so every state is a target.
    assert_eq!(t.from, vec!["*".to_string()]);
    assert_eq!(t.to, vec!["unread", "reading", "finished"]);
    assert!(t.excludes_self_loop);
    assert!(t.provenance.reason.as_deref().unwrap().contains("validated argument"));
}

#[test]
fn discriminated_union_with_react_state() {
    let code = r#"
        type Load = { status: "idle" | "loading" } | { status: "done"; data: string } | { status: "failed"; error: string };
        export function View() {
            const [s, setS] = useState<Load>({ status: "idle" });
            useEffect(() => {
                setS({ status: "loading" });
                fetchIt().then((data) => setS({ status: "done", data }), (error) => setS({ status: "failed", error }));
            }, []);
            return null;
        }
    "#;
    let g = index_sources(&[("view.tsx", code)], &["react"]).unwrap();
    let m = machine(&g, "Load.status");
    assert_eq!(values(m), vec!["idle", "loading", "done", "failed"]);
    assert_eq!(initial(m), vec!["idle"]);
    assert_eq!(updates(m).len(), 3);
    assert!(m.lifecycle);
    // The callbacks run after `setS(loading)`, so it is their prior state.
    for t in updates(m).iter().filter(|t| t.to != ["loading"]) {
        assert_eq!(t.from, vec!["loading"], "{:?}", t.to);
        assert_eq!(t.from_source, FromSource::Sequence);
    }
    let sh = &m.shapes[0];
    assert_eq!(sh.examples["idle"], json!({ "status": "idle" }));
    assert_eq!(sh.examples["done"], json!({ "status": "done", "data": "text" }));
    assert_eq!(sh.examples["failed"], json!({ "status": "failed", "error": "text" }));
}

#[test]
fn comments_between_union_members_keep_the_union() {
    let code = r#"
        type Load =
          | { status: "idle" }
          /** Fetching. */
          | { status: "loading" }
          // Done or not.
          | { status: "done"; data: string };
        type Mode = "explore" /* the default */ | "compare";
        export function View() {
            const [s, setS] = useState<Load>({ status: "idle" });
            const [mode, setMode] = useState<Mode>("explore");
            useEffect(() => { setS({ status: "loading" }); setS({ status: "done", data: "x" }); setMode("compare"); }, []);
            return null;
        }
    "#;
    let g = index_sources(&[("view.tsx", code)], &["react"]).unwrap();
    assert_eq!(values(machine(&g, "Load.status")), vec!["idle", "loading", "done"]);
    assert_eq!(values(machine(&g, "Mode")), vec!["explore", "compare"]);
}

#[test]
fn nested_unions_list_every_shape_and_recursion_stops() {
    let code = r#"
        type Outcome = { kind: "ok"; count: number } | { kind: "error"; message: string };
        type Node = { name: string; children: Node[] };
        interface Job { state: "queued" | "running" | "done"; last?: Outcome; tree: Node }
        export function run(job: Job) { job.state = "running"; }
    "#;
    let g = index_sources(&[("job.ts", code)], &[]).unwrap();
    let sh = &machine(&g, "Job.state").shapes[0];
    let alt = &sh.alternatives[0];
    assert_eq!(alt.path, "last");
    assert_eq!(alt.discriminator.as_deref(), Some("kind"));
    let labels: Vec<&str> = alt.variants.iter().map(|v| v.label.as_str()).collect();
    assert_eq!(labels, vec!["ok", "error"]);
    assert_eq!(sh.examples["*"]["tree"]["children"][0], json!("<Node, recursive>"));
}

#[test]
fn creation_only_fields_are_value_kinds() {
    let code = r#"
        type Change = { kind: "book" | "note"; id: string };
        export function make(): Change[] { return [{ kind: "book", id: "1" }, { kind: "note", id: "2" }]; }
    "#;
    let g = index_sources(&[("change.ts", code)], &[]).unwrap();
    assert!(!machine(&g, "Change.kind").lifecycle);
}

#[test]
fn earlier_write_gives_the_prior_state() {
    let code = r#"
        type SyncState = { status: "idle" | "syncing" | "error" };
        export const useSync = create<SyncState>()((set) => ({
            status: "idle",
            sync: async () => {
                set({ status: "syncing" });
                try {
                    await run();
                    set({ status: "idle" });
                } catch (e) {
                    set({ status: "error" });
                }
            },
        }));
    "#;
    let g = index_sources(&[("sync.ts", code)], &["zustand"]).unwrap();
    let m = machine(&g, "SyncState.status");
    assert_eq!(initial(m), vec!["idle"]);
    let by_to = |v: &str| updates(m).into_iter().find(|t| t.to == [v]).unwrap_or_else(|| panic!("no write of {v}"));
    assert_eq!(by_to("syncing").from, vec!["*"]);
    for v in ["idle", "error"] {
        let t = by_to(v);
        assert_eq!(t.from, vec!["syncing"], "{v}");
        assert_eq!(t.from_source, FromSource::Sequence);
        // Knowing or not knowing the prior state does not change confidence; only
        // which machine the write belongs to does.
        assert_eq!(t.provenance.confidence, Confidence::High);
        assert_eq!(t.trigger, "useSync > sync");
    }
}

#[test]
fn conditional_earlier_write_is_not_a_prior_state() {
    let code = r#"
        type S = { status: "idle" | "busy" | "done" };
        export function step(s: S, go: boolean) {
            if (go) { s.status = "busy"; }
            s.status = "done";
        }
    "#;
    let g = index_sources(&[("s.ts", code)], &[]).unwrap();
    let m = machine(&g, "S.status");
    let done = updates(m).into_iter().find(|t| t.to == ["done"]).unwrap();
    assert_eq!(done.from, vec!["*"]);
}

#[test]
fn redux_cases_name_the_action() {
    let code = r#"
        type BooksState = { status: "idle" | "loading" | "failed" };
        const slice = createSlice({ name: "books", initialState: { status: "idle" } as BooksState, reducers: {}, extraReducers: (builder) => {
            builder.addCase(fetchBooks.pending, (state) => { state.status = "loading"; })
                   .addCase(fetchBooks.rejected, (state) => { state.status = "failed"; });
        } });
    "#;
    let g = index_sources(&[("books.ts", code)], &["@reduxjs/toolkit"]).unwrap();
    let m = machine(&g, "BooksState.status");
    let triggers: Vec<&str> = updates(m).iter().map(|t| t.trigger.rsplit(" > ").next().unwrap()).collect();
    assert_eq!(triggers, vec!["fetchBooks.pending", "fetchBooks.rejected"]);
}

#[test]
fn xstate_machines_are_read_from_config() {
    let code = r#"
        export const fetcher = createMachine({
            id: "fetcher",
            initial: "idle",
            states: {
                idle: { on: { FETCH: "loading" } },
                loading: { invoke: { src: "load", onDone: { target: "done" }, onError: "failed" } },
                failed: { on: { RETRY: { target: "loading" } }, after: { 5000: "idle" } },
                done: { type: "final" },
            },
        });
    "#;
    let g = index_sources(&[("fetcher.ts", code)], &["xstate"]).unwrap();
    let m = machine(&g, "fetcher");
    assert_eq!(m.kind, MachineKind::Explicit);
    assert!(m.lifecycle);
    assert_eq!(values(m), vec!["idle", "loading", "failed", "done"]);
    assert_eq!(initial(m), vec!["idle"]);
    let edges: Vec<(String, String, String)> = updates(m).iter().map(|t| (t.from[0].clone(), t.event.clone().unwrap(), t.to[0].clone())).collect();
    let expect = [
        ("idle", "FETCH", "loading"),
        ("loading", "onDone", "done"),
        ("loading", "onError", "failed"),
        ("failed", "RETRY", "loading"),
        ("failed", "after 5000", "idle"),
    ];
    assert_eq!(edges, expect.map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string())).to_vec());
    assert!(m.states.iter().find(|s| s.value == "done").unwrap().terminal_candidate);
}

#[test]
fn recognizers_only_run_for_their_packages() {
    // Without xstate in package.json, `createMachine` is someone else's function.
    let code = r#"export const m = createMachine({ initial: "a", states: { a: { on: { GO: "b" } }, b: {} } });"#;
    let g = index_sources(&[("m.ts", code)], &["react"]).unwrap();
    assert!(!g.workspace.recognizers.contains(&"xstate".to_string()));
    assert!(g.state_machines.is_empty());
    // Setters apply in any framework, or none.
    assert!(g.workspace.recognizers.contains(&"setters".to_string()));
}

#[test]
fn objects_inside_a_written_array_are_not_updates() {
    let code = r#"
        type Message = { role: "reader" | "companion"; text: string };
        export function Chat() {
            const [messages, setMessages] = useState<Message[]>([]);
            setMessages([...messages, { role: "reader", text: "hi" }]);
            setMessages((existing) => [...existing, { role: "companion", text: "hello" }]);
        }
    "#;
    let g = index_sources(&[("chat.tsx", code)], &["react"]).unwrap();
    assert!(!machine(&g, "Message.role").lifecycle);
}

#[test]
fn local_setter_with_sequence() {
    // A hand-written `set` in a plain module, as in a status tracker.
    let code = r#"
        type SyncStatus = { state: "off" | "idle" | "syncing" };
        export function tracker(configured: () => boolean) {
            let status: SyncStatus = { state: configured() ? "idle" : "off" };
            const set = (next: SyncStatus) => { status = next; };
            return {
                run() {
                    set({ ...status, state: "syncing" });
                    (async () => {
                        try { await work(); set({ state: configured() ? "idle" : "off" }); }
                        catch (e) { set({ state: "idle" }); }
                    })();
                },
            };
        }
    "#;
    let g = index_sources(&[("tracker.ts", code)], &[]).unwrap();
    let m = machine(&g, "SyncStatus.state");
    assert!(m.lifecycle);
    let after: Vec<&marco_graph::Transition> = updates(m).into_iter().filter(|t| t.to != ["syncing"]).collect();
    assert_eq!(after.len(), 2);
    for t in after {
        assert_eq!(t.from, vec!["syncing"], "{:?}", t.to);
    }
}

#[test]
fn a_returned_object_literal_is_built_not_moved() {
    // Built and handed back: the guard on the source row says nothing about an
    // earlier value of the object being returned, which has none.
    let code = r#"
        type Change = { operation: "upsert" | "tombstone"; id: string };
        export function fromRow(row: { operation: string; id: string }): Change {
            if (row.operation === "tombstone") return { operation: "tombstone", id: row.id };
            return { operation: "upsert", id: row.id };
        }
        export function outgoing(deleted: boolean, id: string): Change {
            let change: Change;
            change = deleted ? { operation: "tombstone", id } : { operation: "upsert", id };
            return change;
        }
        export const echo = (c: Change): Change => (c.operation === "upsert" ? { operation: "upsert", id: c.id } : c);
        export function retire(store: Store, c: Change) {
            if (c.operation === "upsert") store.put(c.id, { operation: "tombstone", id: c.id });
        }
    "#;
    let g = index_sources(&[("change.ts", code)], &[]).unwrap();
    let m = machine(&g, "Change.operation");
    let by = |trigger: &str| m.transitions.iter().filter(|t| t.trigger == trigger).collect::<Vec<_>>();
    for trigger in ["fromRow", "outgoing", "echo"] {
        let ts = by(trigger);
        assert!(!ts.is_empty(), "{trigger}");
        for t in ts {
            assert!(t.initial && t.from.is_empty(), "{trigger}: {:?} -> {:?}", t.from, t.to);
        }
    }
    // Handed to a call that may store it over an earlier value: still a move.
    let retire = by("retire");
    assert_eq!(retire.len(), 1);
    assert!(!retire[0].initial);
    assert_eq!(retire[0].from, vec!["upsert"]);
}

#[test]
fn mermaid_export() {
    let code = r#"
        type S = { status: "idle" | "busy" };
        export function start(s: S) { if (s.status === "idle") { s.status = "busy"; } }
    "#;
    let g = index_sources(&[("s.ts", code)], &[]).unwrap();
    let d = crate::export::mermaid(machine(&g, "S.status")).unwrap();
    assert_eq!(d, "stateDiagram-v2\n    state \"idle\" as idle\n    state \"busy\" as busy\n    idle --> busy: start\n");
}

#[test]
fn effects_do_not_follow_the_initial_value() {
    let code = r#"
        type LibraryState = { status: "signed-out" | "opening" | "open" };
        export function Provider({ authed }: { authed: boolean }) {
            const [state, setState] = useState<LibraryState>({ status: "signed-out" });
            useEffect(() => {
                if (!authed) { setState({ status: "signed-out" }); return; }
                setState({ status: "opening" });
                connect().then(() => setState({ status: "open" }));
            }, [authed]);
        }
    "#;
    let g = index_sources(&[("p.tsx", code)], &["react"]).unwrap();
    let m = machine(&g, "LibraryState.status");
    let by_to = |v: &str| updates(m).into_iter().find(|t| t.to == [v]).unwrap();
    assert_eq!(by_to("signed-out").from, vec!["*"]);
    assert_eq!(by_to("opening").from, vec!["*"]);
    assert_eq!(by_to("open").from, vec!["opening"]);
}

#[test]
fn a_ternary_on_the_state_splits_its_prior_states() {
    let code = r#"
        export const tables = { orders: defineTable({ status: v.union(v.literal("placed"), v.literal("paid"), v.literal("shipped"), v.literal("cancelled"), v.literal("refunded")) }) };
        export const cancel = mutation({ args: { id: v.id("orders") }, handler: async (ctx, args) => {
            const order = await ctx.db.get(args.id);
            if (order.status === "shipped") throw new Error("too late");
            await ctx.db.patch(order._id, { status: order.status === "paid" ? "refunded" : "cancelled" });
        } });
    "#;
    let g = index_sources(&[("orders.ts", code)], &["convex"]).unwrap();
    let m = machine(&g, "orders.status");
    let by_to = |v: &str| updates(m).into_iter().find(|t| t.to == [v]).unwrap_or_else(|| panic!("no write of {v}"));
    assert_eq!(by_to("refunded").from, vec!["paid"]);
    assert_eq!(by_to("cancelled").from, vec!["cancelled", "placed", "refunded"]);
}

#[test]
fn an_earlier_write_after_the_guard_wins() {
    let code = r#"
        type Checkout = { step: "address" } | { step: "paying" } | { step: "confirmed" } | { step: "declined" };
        export function Flow() {
            const [checkout, setCheckout] = useState<Checkout>({ step: "address" });
            async function pay() {
                if (checkout.step !== "address") return;
                setCheckout({ step: "paying" });
                try { await charge(); setCheckout({ step: "confirmed" }); }
                catch (e) { setCheckout({ step: "declined" }); }
            }
        }
    "#;
    let g = index_sources(&[("flow.tsx", code)], &["react"]).unwrap();
    let m = machine(&g, "Checkout.step");
    let by_to = |v: &str| updates(m).into_iter().find(|t| t.to == [v]).unwrap();
    assert_eq!(by_to("paying").from, vec!["address"]);
    assert_eq!(by_to("paying").from_source, FromSource::Guard);
    for v in ["confirmed", "declined"] {
        assert_eq!(by_to(v).from, vec!["paying"], "{v}");
        assert_eq!(by_to(v).from_source, FromSource::Sequence);
    }
}

#[test]
fn declared_return_type_picks_the_domain() {
    // Two types allow "failed", declared in other files; the return type decides.
    let contracts = r#"
        export type UpdateStatus = { state: "checking" } | { state: "up-to-date" } | { state: "failed"; problem: string };
    "#;
    let web = r#"
        type Opening = { state: "opening" } | { state: "open" } | { state: "failed"; message: string };
    "#;
    let service = r#"
        export class UpdateService {
            async check(ok: boolean): Promise<UpdateStatus> {
                if (!ok) return { state: "failed", problem: "network" };
                return ok ? { state: "up-to-date" } : ({ state: "failed", problem: "verification" });
            }
        }
        const fallback = (): UpdateStatus => ({ state: "checking" });
        const opened = { state: "failed", message: "x" } satisfies Opening;
    "#;
    let g = index_sources(&[("contracts.ts", contracts), ("web.ts", web), ("service.ts", service)], &[]).unwrap();
    let writes_in = |name: &str| machine(&g, name).transitions.iter().filter(|t| t.write.file == "service.ts").count();
    assert_eq!(writes_in("UpdateStatus.state"), 4);
    assert_eq!(writes_in("Opening.state"), 1);
}

#[test]
fn confidence_follows_how_the_machine_was_chosen() {
    // Book and Shelf both allow "reading", in other folders. An import decides one
    // write; nothing decides the other, which stays listed under both.
    let book = r#"export type Book = { status: "unread" | "reading" | "done" };"#;
    let shelf = r#"export type Shelf = { status: "reading" | "archived" };"#;
    let reader = r#"
        import { Book } from "../types/book";
        export function open(b: any) { b.status = "reading"; }
    "#;
    let other = r#"export function tidy(x: any) { x.status = "reading"; }"#;
    let only = r#"export function finish(b: any) { b.status = "done"; }"#;
    let g = index_sources(
        &[("types/book.ts", book), ("models/shelf.ts", shelf), ("app/reader.ts", reader), ("app/other.ts", other), ("app/only.ts", only)],
        &[],
    )
    .unwrap();
    let write = |m: &str, file: &str| {
        machine(&g, m).transitions.iter().find(|t| t.write.file == file).unwrap_or_else(|| panic!("no write in {file} for {m}")).provenance.clone()
    };
    let p = write("Book.status", "app/reader.ts");
    assert_eq!(p.confidence, Confidence::Medium);
    assert!(p.reason.as_deref().unwrap().contains("imports Book"), "{p:?}");
    assert!(!machine(&g, "Shelf.status").transitions.iter().any(|t| t.write.file == "app/reader.ts"));
    for m in ["Book.status", "Shelf.status"] {
        let p = write(m, "app/other.ts");
        assert_eq!(p.confidence, Confidence::Low);
        assert!(p.reason.as_deref().unwrap().starts_with("could belong to any of"), "{p:?}");
    }
    // A prior state that is not known ("from any state") does not lower confidence.
    let p = write("Book.status", "app/only.ts");
    assert_eq!(p.confidence, Confidence::High);
    assert_eq!(p.reason.as_deref(), Some("the only state machine with this field and value"));
}

#[test]
fn http_clients_resolve_routes_and_keep_callsite_provenance() {
    let code = include_str!("../tests/fixtures/http-clients/client.ts");
    let g = index_sources(&[("client.ts", code)], &["axios"]).unwrap();
    let calls: Vec<_> = g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).collect();
    assert_eq!(calls.len(), 12);
    for call in &calls {
        assert_eq!(g.node(&call.from).unwrap().kind, marco_graph::NodeKind::Function);
        assert_eq!(g.node(&call.from).unwrap().name, "books");
        assert_eq!(g.node(&call.to).unwrap().kind, marco_graph::NodeKind::Endpoint);
        assert_eq!(call.locations[0].file, "client.ts");
        assert!(call.attrs["rawUrl"].is_string());
    }
    let route = |key: &str| calls.iter().find(|c| g.node(&c.to).unwrap().name == key).unwrap();
    assert_eq!(route("GET /api/books").provenance.confidence, Confidence::High);
    assert_eq!(route("PATCH /api/books/{id}").provenance.confidence, Confidence::Medium);
    assert_eq!(route("GET {?}").provenance.confidence, Confidence::Low);
    assert_eq!(route("GET https://example.com/v1/books/{id}").provenance.rule.as_deref(), Some("http/axios"));
    assert!(crate::export::markdown(&g, false).contains("## Calls across layers"));
}

#[test]
fn http_resolution_is_lexical_and_bounded() {
    let code = r#"
      import http from 'axios';
      const url = '/outer';
      const a = b; const b = a;
      function first() { const url = '/inner'; fetch(url); }
      function second(url: string) { fetch(url); }
      function third() { fetch(url); http.get(a); }
      function shadow(fetch: any, http: any) { fetch('/fake'); http.get('/fake'); }
      const client = http.create({ baseURL: 'https://api.example/' });
      client.get('/x'); client.get('https://other.example/x');
      axios.create({}); other.get('/fake');
    "#;
    let g = index_sources(&[("client.ts", code)], &["axios"]).unwrap();
    let routes: Vec<_> = g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).map(|e| g.node(&e.to).unwrap().name.as_str()).collect();
    assert_eq!(routes.len(), 6);
    for name in ["GET /inner", "GET /outer", "GET {?}", "GET https://api.example/x", "GET https://other.example/x"] {
        assert!(routes.contains(&name), "missing {name}: {routes:?}");
    }
}

#[test]
fn http_config_constants_overrides_and_javascript() {
    let code = r#"
      import axios from 'axios';
      const root = '/api';
      const method = 'put';
      const config = { url: root + '/books', method };
      const api = axios.create({ baseURL: 'https://example.com', method: 'post' });
      axios(config);
      api.request({ url: '/books' });
      api.get('/books', { baseURL: 'https://override.com/' });
      fetch('/books', { baseURL: 'ignored' });
      fetch('/books', { ...options });
      fetch('/books', { method: getMethod() });
      const shadow = fetch => fetch('/fake');
    "#;
    let g = index_sources(&[("client.jsx", code)], &["axios"]).unwrap();
    let routes: Vec<_> = g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).map(|e| g.node(&e.to).unwrap().name.as_str()).collect();
    assert_eq!(routes.len(), 6, "{routes:?}");
    for name in ["PUT /api/books", "POST https://example.com/books", "GET https://override.com/books", "GET /books", "{?} /books"] {
        assert!(routes.contains(&name), "missing {name}: {routes:?}");
    }
}

#[test]
fn http_generic_calls_and_tsx() {
    let code = r#"
      import axios from 'axios';
      export const App = () => {
        axios.get<Book[]>('/books');
        fetch(`/books/${book.id}/${compute()}`);
        return <div />;
      };
    "#;
    let g = index_sources(&[("app.tsx", code)], &["axios"]).unwrap();
    let routes: Vec<_> = g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).map(|e| g.node(&e.to).unwrap().name.as_str()).collect();
    assert_eq!(routes.len(), 2, "{routes:?}");
    assert!(routes.contains(&"GET /books"));
    assert!(routes.contains(&"GET /books/{book.id}/{?}"));
}

fn caller_write(body: &str) -> marco_graph::Transition {
    let code = format!(r#"type Order = {{ status: "placed" | "pending" | "paid" }}; {body}"#);
    let g = index_sources(&[("orders.ts", &code)], &[]).unwrap();
    machine(&g, "Order.status").transitions.iter().find(|t| t.to == ["paid"]).unwrap().clone()
}

#[test]
fn caller_guard_maps_parameter_and_keeps_provenance() {
    let t = caller_write(
        r#"
        function markPaid(o: Order) { o.status = "paid"; }
        export function pay(order: Order) { if (order.status !== "placed") throw Error(); markPaid(order); }
    "#,
    );
    assert_eq!(t.from, ["placed"]);
    assert_eq!(t.from_source, FromSource::Caller);
    assert_eq!(t.guards[0].caller.as_deref(), Some("pay"));
    assert_eq!(t.guards[0].location.file, "orders.ts");
    assert_eq!(t.guards[0].location.line, 3);
    assert!(t.guards[0].text.contains("placed"));
}

#[test]
fn caller_guards_union_all_callers() {
    let t = caller_write(
        r#"
        const markPaid = (o: Order) => { o.status = "paid"; };
        function pay(o: Order) { if (o.status === "placed") markPaid(o); }
        function settle(o: Order) { if (o.status === "pending") markPaid(o); }
    "#,
    );
    assert_eq!(t.from, ["pending", "placed"]);
    assert_eq!(t.guards.len(), 2);
}

#[test]
fn caller_guard_depth_two_and_depth_limit() {
    let t = caller_write(
        r#"
        function markPaid(o: Order) { o.status = "paid"; }
        function middle(x: Order) { markPaid(x); }
        function pay(y: Order) { if (y.status === "placed") middle(y); }
    "#,
    );
    assert_eq!(t.from, ["placed"]);
    assert_eq!(t.guards[0].caller.as_deref(), Some("pay"));
    let t = caller_write(
        r#"
        function markPaid(o: Order) { o.status = "paid"; }
        function middle(x: Order) { markPaid(x); }
        function outer(y: Order) { middle(y); }
        function pay(z: Order) { if (z.status === "placed") outer(z); }
    "#,
    );
    assert_eq!(t.from, ["*"]);
}

#[test]
fn caller_guard_unknown_paths_do_not_narrow() {
    for body in [
        r#"function markPaid(o: Order) { o.status = "paid"; }
            function pay(o: Order) { if (o.status === "placed") markPaid(o); }
            function other(o: Order) { markPaid(o); }"#,
        r#"function markPaid(o: Order) { o.status = "paid"; }
            function pay(o: Order, other: Order) { if (other.status === "placed") markPaid(o); }"#,
        r#"function markPaid(o: Order) { o.status = "paid"; }
            function loop(o: Order) { markPaid(o); loop(o); }"#,
        r#"function markPaid(o: Order) { o.status = "paid"; }
            function a(o: Order) { markPaid(o); b(o); }
            function b(o: Order) { a(o); }"#,
        r#"export function markPaid(o: Order) { o.status = "paid"; }
            function pay(o: Order) { if (o.status === "placed") markPaid(o); }"#,
        r#"function markPaid(o: Order) { o.status = "paid"; }
            const callback = markPaid;
            function pay(o: Order) { if (o.status === "placed") markPaid(o); }"#,
    ] {
        assert_eq!(caller_write(body).from, ["*"], "{body}");
    }
}

#[test]
fn caller_imported_helper_remains_open_to_external_callers() {
    let g = index_sources(
        &[
            ("helpers.ts", r#"type Order = { status: "placed" | "paid" }; export function markPaid(o: Order) { o.status = "paid"; }"#),
            (
                "routes/pay.ts",
                r#"import { markPaid as finish } from "../helpers";
            export function pay(o) { if (o.status !== "placed") return; finish(o); }"#,
            ),
        ],
        &[],
    )
    .unwrap();
    assert_eq!(machine(&g, "Order.status").transitions[0].from, ["*"]);
}

#[test]
fn caller_object_method_and_this() {
    let t = caller_write(
        r#"
        const service = {
            markPaid(o: Order) { o.status = "paid"; },
            pay(x: Order) { if (x.status === "placed") this.markPaid(x); }
        };
    "#,
    );
    assert_eq!(t.from, ["placed"]);
    let t = caller_write(
        r#"
        const service = { markPaid(o: Order) { o.status = "paid"; } };
        function pay(x: Order) { if (x.status === "placed") service.markPaid(x); }
    "#,
    );
    assert_eq!(t.from, ["placed"]);
}

#[test]
fn caller_guard_shared_module_store() {
    let t = caller_write(
        r#"
        const store = { status: "pending" };
        function markPaid() { store.status = "paid"; }
        function pay() { if (store.status === "placed") markPaid(); }
    "#,
    );
    assert_eq!(t.from, ["placed"]);
}

#[test]
fn caller_guard_stale_checks_and_shadowing_stay_unknown() {
    for body in [
        r#"function markPaid(o: Order) { o.status = "paid"; }
            function pay(o: Order) { if (o.status !== "placed") return; o.status = "pending"; markPaid(o); }"#,
        r#"function markPaid(o: Order) { o.status = "paid"; }
            function pay(o: Order) { if (o.status !== "placed") return; mutate(o); markPaid(o); }"#,
        r#"function markPaid(o: Order) { if (flag) o.status = "pending"; o.status = "paid"; }
            function pay(o: Order) { if (o.status === "placed") markPaid(o); }"#,
        r#"function markPaid(o: Order) { o.status = "paid"; }
            function pay(o: Order) { if (o.status === "placed") { const o = another; markPaid(o); } }"#,
        r#"function markPaid(o: Order) { o.status = "paid"; }
            function pay(o: Order) { if (o.status === "placed") { const alias = o; alias.status = "pending"; markPaid(o); } }"#,
    ] {
        assert_eq!(caller_write(body).from, ["*"], "{body}");
    }
}

#[test]
fn caller_class_method_same_this() {
    let t = caller_write(
        r#"
        class Checkout {
            markPaid() { this.status = "paid"; }
            pay() { if (this.status === "placed") this.markPaid(); }
        }
    "#,
    );
    assert_eq!(t.from, ["placed"]);
}

#[test]
fn caller_guard_argument_position_and_local_precedence() {
    let t = caller_write(
        r#"
        function markPaid(unrelated: Order, o: Order) { o.status = "paid"; }
        function pay(x: Order, y: Order) { if (y.status === "placed") markPaid(x, y); }
    "#,
    );
    assert_eq!(t.from, ["placed"]);
    let t = caller_write(
        r#"
        function markPaid(o: Order) { if (o.status === "pending") o.status = "paid"; }
        function pay(x: Order) { if (x.status === "placed") markPaid(x); }
    "#,
    );
    assert_eq!(t.from, ["pending"]);
    assert_eq!(t.from_source, FromSource::Guard);
    let t = caller_write(
        r#"
        function markPaid(o: Order) { o.status = "pending"; o.status = "paid"; }
        function pay(x: Order) { if (x.status === "placed") markPaid(x); }
    "#,
    );
    assert_eq!(t.from, ["pending"]);
    assert_eq!(t.from_source, FromSource::Sequence);
    assert_eq!(caller_write(r#"function markPaid(o: Order) { o.status = "paid"; }"#).from, ["*"]);
}

#[test]
fn flow_reads_and_calls_lead_to_state() {
    let types = r#"
        export type Order = { status: "open" | "paid" | "shipped" };
    "#;
    let code = r#"
        import type { Order } from "./types";
        function ship(o: Order) { if (o.status === "paid") { o.status = "shipped"; } }
        function badge(o: Order) { switch (o.status) { case "open": return "a"; case "paid": return "b"; } }
        function isDone(o: Order) { return ["paid", "shipped"].includes(o.status); }
        export function checkout(o: Order) { ship(o); log(o); }
        function log(o: Order) { console.log(o); }
    "#;
    let g = index_sources(&[("types.ts", types), ("orders.ts", code)], &[]).unwrap();
    let edges = |kind: marco_graph::EdgeKind| -> Vec<(String, String)> {
        let mut v: Vec<_> = g.edges.iter().filter(|e| e.kind == kind).map(|e| (e.from.clone(), e.to.clone())).collect();
        v.sort();
        v
    };
    let domain = &machine(&g, "Order.status").domain;
    let reads = edges(marco_graph::EdgeKind::Reads);
    for f in ["badge", "isDone", "ship"] {
        assert!(reads.contains(&(format!("fn:orders.ts:{f}"), domain.clone())), "{f} reads: {reads:?}");
    }
    let read = g.edges.iter().find(|e| e.from == "fn:orders.ts:badge").unwrap();
    assert_eq!(read.attrs["values"], json!(["open", "paid"]));
    // checkout -> ship leads to a write; checkout -> log leads nowhere and is left out.
    assert_eq!(edges(marco_graph::EdgeKind::Calls), vec![("fn:orders.ts:checkout".to_string(), "fn:orders.ts:ship".to_string())]);
    // The writer is the same node the transition's writes edge points from.
    assert!(g.edges.iter().any(|e| e.kind == marco_graph::EdgeKind::Writes && e.from == "fn:orders.ts:ship"));
}

#[test]
fn ts_enum_on_a_class_field_is_a_machine() {
    let entity = r#"
        export enum OrderStatus { Draft = "draft", Paid = "paid", Shipped = "shipped", Cancelled = "cancelled" }
        export class Order { id: string; status: OrderStatus; }
    "#;
    let service = r#"
        import { Order, OrderStatus } from "./order.entity";
        export class OrderService {
            create(): Order { const o = new Order(); o.status = OrderStatus.Draft; return o; }
            pay(o: Order) {
                if (o.status !== OrderStatus.Draft) throw new Error("not a draft");
                o.status = OrderStatus.Paid;
            }
            ship(o: Order) { if (OrderStatus.Paid === o.status) { o.status = OrderStatus.Shipped; } }
            label(o: Order) { switch (o.status) { case OrderStatus.Cancelled: return "x"; default: return "y"; } }
        }
    "#;
    let g = index_sources(&[("order.entity.ts", entity), ("order.service.ts", service)], &[]).unwrap();
    let m = machine(&g, "OrderStatus");
    assert_eq!(values(m), vec!["draft", "paid", "shipped", "cancelled"]);
    assert_eq!(m.holders, vec!["holder:Order.status"]);
    let to = |v: &str| m.transitions.iter().find(|t| t.to == vec![v.to_string()]).unwrap_or_else(|| panic!("no write of {v}"));
    assert_eq!(to("paid").from, vec!["draft"]);
    assert_eq!(to("shipped").from, vec!["paid"]);
    assert!(
        g.edges.iter().any(|e| e.kind == marco_graph::EdgeKind::Reads
            && e.from == "fn:order.service.ts:OrderService.label"
            && e.attrs["values"] == json!(["cancelled"])),
        "{:#?}",
        g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Reads).collect::<Vec<_>>()
    );
}

#[test]
fn const_arrays_and_zod_enums_name_states() {
    let code = r#"
        export const JOB_STATES = ["queued", "running", "done"] as const;
        export type JobState = (typeof JOB_STATES)[number];
        export interface Job { state: JobState }
        export const InvoiceStatus = z.enum(["open", "paid", "void"]);
        export type InvoiceStatus = z.infer<typeof InvoiceStatus>;
        export interface Invoice { status: InvoiceStatus }
        export function run(j: Job) { if (j.state === "queued") j.state = "running"; }
        export function pay(i: Invoice) { if (i.status !== "open") return; i.status = "paid"; }
    "#;
    let g = index_sources(&[("jobs.ts", code)], &[]).unwrap();
    let job = machine(&g, "JobState");
    assert_eq!(values(job), vec!["queued", "running", "done"]);
    assert_eq!(updates(job)[0].from, vec!["queued"]);
    let invoice = machine(&g, "InvoiceStatus");
    assert_eq!(values(invoice), vec!["open", "paid", "void"]);
    assert_eq!(invoice.holders, vec!["holder:Invoice.status"]);
    assert_eq!(updates(invoice)[0].from, vec!["open"]);
}

#[test]
fn prisma_enum_with_client_writes() {
    let schema = r#"
        enum DocumentStatus {
          DRAFT
          PENDING
          COMPLETED
        }
        model Document {
          id     Int            @id
          status DocumentStatus @default(DRAFT)
        }
    "#;
    let code = r#"
        import { DocumentStatus, prisma } from "@documenso/prisma";
        export async function createDocument(title: string) {
            return prisma.document.create({ data: { title, status: DocumentStatus.DRAFT } });
        }
        export async function sendDocument(id: number) {
            const doc = await prisma.document.findUniqueOrThrow({ where: { id } });
            if (doc.status !== DocumentStatus.DRAFT) throw new Error("already sent");
            await prisma.document.update({ where: { id }, data: { status: DocumentStatus.PENDING } });
        }
        export async function complete(id: number) {
            await prisma.document.update({ where: { id }, data: { status: "COMPLETED" } });
        }
        export async function reopen(id: number, draft: boolean) {
            await prisma.document.updateMany({
                where: { id, status: { in: [DocumentStatus.PENDING, "COMPLETED"] } },
                data: draft ? { status: DocumentStatus.DRAFT } : { status: DocumentStatus.PENDING },
            });
        }
        export async function finish(id: number) {
            await prisma.document.updateMany({ where: { id, status: { not: "COMPLETED" } }, data: { status: "COMPLETED" } });
        }
    "#;
    let g = index_sources(&[("prisma/schema.prisma", schema), ("document.ts", code)], &["@prisma/client"]).unwrap();
    let m = machine(&g, "DocumentStatus");
    assert_eq!(values(m), vec!["DRAFT", "PENDING", "COMPLETED"]);
    assert_eq!(m.holders, vec!["holder:Document.status"]);
    assert_eq!(initial(m), vec!["DRAFT"]);
    let to = |v: &str| m.transitions.iter().find(|t| t.trigger == "sendDocument" && t.to == vec![v.to_string()]).unwrap();
    assert_eq!(to("PENDING").from, vec!["DRAFT"]);
    assert_eq!(to("PENDING").provenance.rule.as_deref(), Some("prisma/update"));
    let by = |trigger: &str, v: &str| {
        m.transitions.iter().find(|t| t.trigger == trigger && t.to == vec![v.to_string()]).unwrap_or_else(|| panic!("{trigger} -> {v}"))
    };
    assert_eq!(by("complete", "COMPLETED").from, vec!["*"]);
    assert_eq!(by("reopen", "DRAFT").from, vec!["COMPLETED", "PENDING"]);
    assert_eq!(by("reopen", "PENDING").from, vec!["COMPLETED", "PENDING"]);
    assert_eq!(by("finish", "COMPLETED").from, vec!["DRAFT", "PENDING"]);
    assert!(g.nodes.iter().any(|n| n.id == "table:Document"));
}

#[test]
fn react_state_variables_hold_states() {
    let menu = r#"export type SavedStatus = "saved" | "new" | "modified";"#;
    let code = r#"
        import type { SavedStatus } from "./menu";
        export function Report({ session }) {
            const [saved, setSaved] = useState<SavedStatus>(session ? (session.saved as SavedStatus) : "new");
            const [status, setStatus] = useState<"loading" | "success" | "error">("loading");
            function onChange(dirty: boolean) { setSaved(dirty ? "modified" : "saved"); }
            async function load() {
                try { await fetchIt(); setStatus("success"); } catch { setStatus(() => "error"); }
            }
            return null;
        }
    "#;
    let g = index_sources(&[("menu.ts", menu), ("report.tsx", code)], &["react"]).unwrap();
    let status = machine(&g, "Report.status");
    assert_eq!(values(status), vec!["loading", "success", "error"]);
    assert_eq!(initial(status), vec!["loading"]);
    let tos: Vec<_> = updates(status).iter().map(|t| (t.trigger.as_str(), t.to.clone())).collect();
    assert_eq!(tos, vec![("Report > load", vec!["success".to_string()]), ("Report > load", vec!["error".to_string()])]);
    let saved = machine(&g, "SavedStatus");
    assert!(saved.holders.contains(&"holder:Report.saved".to_string()));
    assert_eq!(initial(saved), vec!["saved", "new", "modified"]);
    // One write that can store either value (the condition is not about the state).
    assert_eq!(updates(saved).iter().map(|t| t.to.clone()).collect::<Vec<_>>(), vec![vec!["modified".to_string(), "saved".to_string()]]);
    assert!(saved.transitions.iter().all(|t| t.provenance.confidence == Confidence::High));
}

#[test]
fn zod_object_fields_and_unions_hold_states() {
    let code = r#"
        export const Info = z.object({ id: z.string(), status: z.enum(["running", "exited"]) }).meta({ ref: "Pty" });
        export type Info = z.infer<typeof Info>;
        export const Status = z.union([
            z.object({ type: z.literal("idle") }),
            z.object({ type: z.literal("retry"), attempt: z.number() }),
            z.object({ type: z.literal("busy") }),
        ]);
        export function exit(session: { info: Info }) { session.info.status = "exited"; }
    "#;
    let g = index_sources(&[("pty.ts", code)], &[]).unwrap();
    let info = machine(&g, "Info.status");
    assert_eq!(values(info), vec!["running", "exited"]);
    assert_eq!(updates(info)[0].to, vec!["exited"]);
    assert_eq!(values(machine(&g, "Status.type")), vec!["idle", "retry", "busy"]);
}

#[test]
fn prisma_create_without_the_field_starts_at_its_default() {
    let schema = r#"
        enum Status {
          DRAFT
          SENT
        }
        model Invoice {
          id     Int    @id
          status Status @default(DRAFT)
        }
    "#;
    let code = r#"
        import { prisma } from "./db";
        export async function draft(total: number) {
            return prisma.invoice.create({ data: { total } });
        }
        export async function copy(source: object) {
            return prisma.invoice.create({ data: { ...source } });
        }
        export async function send(id: number) {
            await prisma.invoice.update({ where: { id, status: "DRAFT" }, data: { status: "SENT" } });
        }
    "#;
    let g = index_sources(&[("prisma/schema.prisma", schema), ("invoice.ts", code)], &["@prisma/client"]).unwrap();
    let m = machine(&g, "Status");
    assert_eq!(initial(m), vec!["DRAFT"]);
    let creates: Vec<_> = m.transitions.iter().filter(|t| t.initial).collect();
    // The spread may set the status, so only `draft` is known to use the default.
    assert_eq!(creates.len(), 1, "{creates:?}");
    assert_eq!((creates[0].trigger.as_str(), creates[0].to.clone()), ("draft", vec!["DRAFT".to_string()]));
    assert!(creates[0].provenance.reason.as_deref().unwrap().contains("column default"));
}

#[test]
fn typeorm_column_default_and_repository_writes() {
    let entity = r#"
        export enum DraftOrderStatus { OPEN = "open", COMPLETED = "completed" }
        @Entity()
        export class DraftOrder {
          @Column({ type: "enum", enum: DraftOrderStatus, default: "open" })
          status: DraftOrderStatus
        }
    "#;
    let service = r#"
        import { DraftOrder, DraftOrderStatus } from "../models/draft-order";
        export class DraftOrderService {
          async create(cartId: string) {
            const draftOrderRepo = this.manager.withRepository(this.draftOrderRepository_);
            const draft = draftOrderRepo.create({ cart_id: cartId });
            return draftOrderRepo.save(draft);
          }
          async copy(key: string) {
            const draftOrderRepo = this.manager.withRepository(this.draftOrderRepository_);
            return draftOrderRepo.create({ [key]: "completed" });
          }
          async registerCartCompletion(id: string) {
            const draftOrderRepo = this.manager.withRepository(this.draftOrderRepository_);
            return draftOrderRepo.update({ id }, { status: DraftOrderStatus.COMPLETED });
          }
        }
    "#;
    let g = index_sources(&[("models/draft-order.ts", entity), ("services/draft-order.ts", service)], &["typeorm"]).unwrap();
    let m = machine(&g, "DraftOrderStatus");
    assert_eq!(initial(m), vec!["open"]);
    let create = m.transitions.iter().find(|t| t.initial).expect("create from the default");
    assert_eq!((create.trigger.as_str(), create.to.clone()), ("create", vec!["open".to_string()]));
    assert_eq!(create.provenance.rule.as_deref(), Some("typeorm/create"));
    assert!(!m.transitions.iter().any(|t| t.trigger == "copy" && t.initial), "a computed key may set the column");
    let done = m.transitions.iter().find(|t| t.to == vec!["completed".to_string()]).expect("update");
    assert_eq!((done.kind, done.trigger.as_str()), (marco_graph::WriteKind::Update, "registerCartCompletion"));
}

fn edges(g: &Graph, kind: marco_graph::EdgeKind) -> Vec<(&str, &str)> {
    g.edges.iter().filter(|e| e.kind == kind).map(|e| (e.from.as_str(), e.to.as_str())).collect()
}

#[test]
fn convex_references_link_to_their_functions() {
    let server = r#"
        import { mutation, query } from "./_generated/server";
        import { v } from "convex/values";
        export const list = query({ args: {}, handler: async (ctx) => ctx.db.query("books").collect() });
        export const setStatus = mutation({
            args: { id: v.id("books"), status: v.union(v.literal("unread"), v.literal("read")) },
            handler: async (ctx, args) => { await ctx.db.patch(args.id, { status: args.status }); },
        });
    "#;
    let schema = r#"
        import { defineSchema, defineTable } from "convex/server";
        import { v } from "convex/values";
        export default defineSchema({ books: defineTable({ status: v.union(v.literal("unread"), v.literal("read")) }) });
    "#;
    let client = r#"
        import { useMutation, useQuery } from "convex/react";
        import { api } from "../convex/_generated/api";
        export type BookStatus = "unread" | "read";
        export function Shelf() {
            const books = useQuery(api.books.list);
            const setStatus = useMutation(api.books.setStatus);
            const [filter, setFilter] = useState<BookStatus>("unread");
            return null;
        }
        export const reference = () => makeFunctionReference("books:list");
        export const unrelated = () => format("time:hours");
    "#;
    let g = index_sources(&[("convex/books.ts", server), ("convex/schema.ts", schema), ("src/Shelf.tsx", client)], &["convex"]).unwrap();
    let requests = edges(&g, marco_graph::EdgeKind::Requests);
    assert!(requests.contains(&("fn:src/Shelf.tsx:Shelf", "endpoint:convex:books.setStatus")), "{requests:?}");
    assert!(requests.contains(&("fn:src/Shelf.tsx:Shelf", "endpoint:convex:books.list")));
    assert!(requests.contains(&("fn:src/Shelf.tsx:reference", "endpoint:convex:books.list")), "{requests:?}");
    assert_eq!(requests.len(), 3, "{requests:?}");
    let serves = edges(&g, marco_graph::EdgeKind::Serves);
    assert!(serves.contains(&("endpoint:convex:books.setStatus", "fn:convex/books.ts:mutation:setStatus > handler")), "{serves:?}");
    // The handler is the same node the write comes from.
    let writes = edges(&g, marco_graph::EdgeKind::Writes);
    assert!(writes.iter().any(|(from, _)| *from == "fn:convex/books.ts:mutation:setStatus > handler"), "{writes:?}");
    // The client's union mirrors the table's validator.
    let mirrors = edges(&g, marco_graph::EdgeKind::Mirrors);
    assert_eq!(mirrors.len(), 1, "{mirrors:?}");
}

#[test]
fn http_calls_link_to_declared_routes() {
    let index = r#"
        import express from "express";
        import books from "./routes/books";
        const app = express();
        app.use("/api", books);
    "#;
    let routes = r#"
        import { Router } from "express";
        const router = Router();
        router.get("/books/:id", async (req, res) => { res.json({}); });
        router.post("/books/:id/finish", finish);
        async function finish(req, res) { book.status = "read"; }
        export default router;
    "#;
    let next = r#"
        export async function GET(request: Request) { return Response.json([]); }
    "#;
    let client = r#"
        import axios from "axios";
        export async function load(id: string) { return axios.get(`/api/books/${id}`); }
        export async function done(id: string) { return axios.post(`/api/books/${id}/finish`, {}); }
        export async function shelves() { return fetch("https://example.com/api/shelves?all=1"); }
        export async function unknown() { return fetch("/api/nowhere"); }
    "#;
    let g = index_sources(
        &[("server/index.ts", index), ("server/routes/books.ts", routes), ("web/app/api/shelves/route.ts", next), ("web/client.ts", client)],
        &["express", "axios"],
    )
    .unwrap();
    let requests = edges(&g, marco_graph::EdgeKind::Requests);
    assert!(requests.contains(&("fn:web/client.ts:load", "endpoint:http:GET /api/books/:id")), "{requests:?}");
    assert!(requests.contains(&("fn:web/client.ts:done", "endpoint:http:POST /api/books/:id/finish")));
    assert!(requests.contains(&("fn:web/client.ts:shelves", "endpoint:http:GET /api/shelves")));
    assert!(requests.contains(&("fn:web/client.ts:unknown", "endpoint:http:GET /api/nowhere")), "unmatched calls keep their own endpoint");
    let serves = edges(&g, marco_graph::EdgeKind::Serves);
    assert!(serves.contains(&("endpoint:http:GET /api/books/:id", "fn:server/routes/books.ts:GET /api/books/:id")), "{serves:?}");
    assert!(serves.contains(&("endpoint:http:POST /api/books/:id/finish", "fn:server/routes/books.ts:finish")));
    assert!(serves.contains(&("endpoint:http:GET /api/shelves", "fn:web/app/api/shelves/route.ts:GET")));
    // A client call is not a route: `axios.post(url, {})` names no handler.
    assert!(!g.nodes.iter().any(|n| n.id.starts_with("endpoint:http:POST /api/books/{id}")));
    // A URL naming another host may be someone else's API: matched, but not certain.
    let external = g.edges.iter().find(|e| e.from == "fn:web/client.ts:shelves" && e.kind == marco_graph::EdgeKind::Requests).unwrap();
    assert_eq!(external.provenance.confidence, marco_graph::Confidence::Medium);
}

#[test]
fn remix_routes_and_the_fetchers_and_forms_that_call_them() {
    let cancel = r#"
        import { json } from "@remix-run/node";
        export async function action({ params }) { run.status = "canceled"; return json({}); }
    "#;
    let page = r#"
        import { Form, useFetcher } from "@remix-run/react";
        export async function loader() { return null; }
        export async function action() { run.status = "queued"; return null; }
        export default function Run({ id }) {
            const fetcher = useFetcher();
            const refresh = () => fetcher.load(`/resources/runs/${id}/logs`);
            return (
                <>
                    <Form method="post" action={`/resources/runs/${id}/cancel`}><button /></Form>
                    <fetcher.Form method="post"><button /></fetcher.Form>
                </>
            );
        }
    "#;
    let logs = r#"
        export const loader = createLoaderApiRoute({}, async ({ params }) => { return null; });
    "#;
    let helper = r#"export function format() { return 1; }"#;
    let g = index_sources(
        &[
            ("app/routes/resources.runs.$runId.cancel.ts", cancel),
            ("app/routes/_app.runs.$runId/route.tsx", page),
            ("app/routes/_app.runs.$runId/format.ts", helper),
            ("app/routes/resources.runs.$runId.logs.ts", logs),
        ],
        &["@remix-run/react"],
    )
    .unwrap();
    let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).filter(|i| i.starts_with("endpoint:http:")).collect();
    assert!(ids.contains(&"endpoint:http:ACTION /resources/runs/:runId/cancel"), "{ids:?}");
    assert!(ids.contains(&"endpoint:http:GET /runs/:runId") && ids.contains(&"endpoint:http:ACTION /runs/:runId"), "{ids:?}");
    let requests = edges(&g, marco_graph::EdgeKind::Requests);
    let page_fn = "fn:app/routes/_app.runs.$runId/route.tsx:Run";
    assert!(requests.contains(&(page_fn, "endpoint:http:ACTION /resources/runs/:runId/cancel")), "{requests:?}");
    assert!(requests.contains(&(page_fn, "endpoint:http:ACTION /runs/:runId")), "a form without an action posts to its own route");
    assert!(requests.iter().any(|(_, to)| *to == "endpoint:http:GET /resources/runs/:runId/logs"), "{requests:?}");
    let serves = edges(&g, marco_graph::EdgeKind::Serves);
    assert!(
        serves.contains(&(
            "endpoint:http:GET /resources/runs/:runId/logs",
            "fn:app/routes/resources.runs.$runId.logs.ts:loader > GET /resources/runs/:runId/logs"
        )),
        "{serves:?}"
    );
}

#[test]
fn ipc_directions_and_trpc_routers_resolve_per_module() {
    let main = r#"
        import { ipcMain } from "electron";
        ipcMain.on("status", (_event, s) => { job.state = s; });
        export function push(win) { win.webContents.send("status", "done"); }
    "#;
    let preload = r#"
        import { ipcRenderer } from "electron";
        ipcRenderer.on("status", (_event, s) => { view.state = s; });
        export function report(s) { ipcRenderer.send("status", s); }
    "#;
    let books = r#"
        import { router, publicProcedure } from "../trpc";
        export const router = createTRPCRouter({
            finish: publicProcedure.mutation(async () => 1),
        });
    "#;
    let users = r#"
        export const router = createTRPCRouter({
            ban: publicProcedure.mutation(async () => 1),
        });
    "#;
    let root = r#"
        import { router as books } from "./books";
        export const appRouter = createTRPCRouter({ books });
    "#;
    let g = index_sources(
        &[("desktop/main.ts", main), ("desktop/preload.ts", preload), ("api/books.ts", books), ("api/users.ts", users), ("api/root.ts", root)],
        &["electron", "@trpc/server"],
    )
    .unwrap();
    let requests = edges(&g, marco_graph::EdgeKind::Requests);
    assert!(requests.contains(&("fn:desktop/preload.ts:report", "endpoint:ipc:main:status")), "{requests:?}");
    assert!(requests.contains(&("fn:desktop/main.ts:push", "endpoint:ipc:renderer:status")), "{requests:?}");
    let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).filter(|i| i.starts_with("endpoint:trpc:")).collect();
    assert!(ids.contains(&"endpoint:trpc:books.finish"), "{ids:?}");
    assert!(ids.contains(&"endpoint:trpc:ban") && !ids.contains(&"endpoint:trpc:books.ban"), "{ids:?}");
}

#[test]
fn ipc_tauri_and_trpc_link_across_processes() {
    let main = r#"
        import { ipcMain } from "electron";
        const SAVE = "notes:save";
        ipcMain.handle(SAVE, async (_event, note) => { note.state = "saved"; });
    "#;
    let preload = r#"
        import { ipcRenderer } from "electron";
        export function save(note) { return ipcRenderer.invoke("notes:save", note); }
        export function dynamic(channel) { return ipcRenderer.invoke(channel); }
    "#;
    let rust = r#"
        /// Opens a book.
        #[tauri::command]
        #[allow(unused)]
        pub async fn open_book(path: String) -> Result<(), String> { Ok(()) }
        fn helper() {}
    "#;
    let ui = r#"
        import { invoke } from "@tauri-apps/api/core";
        export async function open(path: string) { await invoke("open_book", { path }); }
        export async function missing() { await invoke("not_a_command"); }
    "#;
    let router = r#"
        import { createTRPCRouter, publicProcedure } from "../trpc";
        export const booksRouter = createTRPCRouter({
            finish: publicProcedure.input(z.string()).mutation(async ({ input }) => { return input; }),
        });
        export const appRouter = createTRPCRouter({ books: booksRouter });
    "#;
    let page = r#"
        import { api } from "~/trpc/react";
        export function Finish() { const m = api.books.finish.useMutation(); return null; }
    "#;
    let g = index_sources(
        &[
            ("desktop/main.ts", main),
            ("desktop/preload.ts", preload),
            ("src-tauri/src/lib.rs", rust),
            ("src/open.ts", ui),
            ("server/api/root.ts", router),
            ("app/Finish.tsx", page),
        ],
        &["electron", "@tauri-apps/api", "@trpc/server"],
    )
    .unwrap();
    let requests = edges(&g, marco_graph::EdgeKind::Requests);
    let serves = edges(&g, marco_graph::EdgeKind::Serves);
    assert!(requests.contains(&("fn:desktop/preload.ts:save", "endpoint:ipc:main:notes:save")), "{requests:?}");
    assert!(serves.contains(&("endpoint:ipc:main:notes:save", "fn:desktop/main.ts:ipc:notes:save")), "{serves:?}");
    assert!(requests.contains(&("fn:src/open.ts:open", "endpoint:tauri:open_book")));
    assert!(serves.contains(&("endpoint:tauri:open_book", "fn:src-tauri/src/lib.rs:open_book")));
    assert!(!requests.iter().any(|(_, to)| to.contains("not_a_command") || to.ends_with(":ipc:")));
    assert!(requests.contains(&("fn:app/Finish.tsx:Finish", "endpoint:trpc:books.finish")));
    assert!(serves.iter().any(|(from, _)| *from == "endpoint:trpc:books.finish"), "{serves:?}");
    assert!(!g.nodes.iter().any(|n| n.id == "endpoint:tauri:helper"));
}

#[test]
fn functions_carry_a_fingerprint_of_their_code() {
    let types = r#"export type Order = { status: "open" | "paid" };"#;
    let hash = |code: String| {
        let g = index_sources(&[("types.ts", types), ("orders.ts", &code)], &[]).unwrap();
        g.nodes.iter().find(|n| n.id == "fn:orders.ts:pay").and_then(|n| n.attrs.get("hash")).cloned()
    };
    let src = |body: &str| format!("import type {{ Order }} from \"./types\";\nfunction pay(o: Order) {{ {body} }}\n");
    let one = hash(src(r#"if (o.status === "open") { o.status = "paid"; }"#)).expect("a writer has a hash");
    assert_eq!(hash(src(r#"if (o.status === "open") {   o.status  =  "paid"; }"#)), Some(one.clone()), "whitespace does not count");
    assert_eq!(hash(format!("\n\n{}", src(r#"if (o.status === "open") { o.status = "paid"; }"#))), Some(one.clone()), "moving does not count");
    assert_ne!(hash(src(r#"if (o.status === "open") { audit(o); o.status = "paid"; }"#)), Some(one), "an edit does");
}

#[test]
fn java_enums_fields_and_guarded_writes() {
    let state = r#"
        package shop.api;
        public enum JobState { QUEUED, RUNNING, PAUSED, DONE, FAILED }
    "#;
    let job = r#"
        package shop.domain;
        import shop.api.JobState;
        import static shop.api.JobState.RUNNING;
        public class Job {
            private JobState state = JobState.QUEUED;
            private JobState saved;
            public Job() { this.state = JobState.QUEUED; }
            public void start() {
                switch (state) {
                    case QUEUED:
                    case PAUSED:
                        this.state = RUNNING;
                        break;
                    default:
                        throw new IllegalStateException();
                }
            }
            public void pause() {
                if (state != RUNNING) throw new IllegalStateException();
                saved = state;
                state = JobState.PAUSED;
            }
            public void resume() { if (state == JobState.PAUSED) { state = saved; } }
            public void finish(boolean ok) { if (state.equals(RUNNING)) { this.state = ok ? JobState.DONE : JobState.FAILED; } }
            public void reset() { this.state = JobState.QUEUED; }
        }
    "#;
    let service = r#"
        package shop.service;
        import shop.api.JobState;
        class Admin { void kill(Job job) { job.setState(JobState.FAILED); } }
    "#;
    let copy = r#"
        package shop.client;
        public enum JobState { QUEUED, RUNNING }
    "#;
    let test = r#"
        package shop.domain;
        class JobTest { private JobState state; void t() { state = JobState.DONE; } }
    "#;
    let g = index_sources(
        &[
            ("api/src/main/java/shop/api/JobState.java", state),
            ("core/src/main/java/shop/domain/Job.java", job),
            ("core/src/main/java/shop/service/Admin.java", service),
            ("client/src/main/java/shop/client/JobState.java", copy),
            ("core/src/test/java/shop/domain/JobTest.java", test),
        ],
        &[],
    )
    .unwrap();
    let m = machine(&g, "JobState");
    assert_eq!(m.domain, "domain:java:JobState", "the unused client copy does not force a qualified id");
    assert_eq!(values(m), vec!["QUEUED", "RUNNING", "PAUSED", "DONE", "FAILED"]);
    assert_eq!(initial(m), vec!["QUEUED"]);
    let t = |trigger: &str| -> Vec<(Vec<String>, Vec<String>)> {
        m.transitions.iter().filter(|t| t.trigger == trigger).map(|t| (t.from.clone(), t.to.clone())).collect()
    };
    let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(t("start"), vec![(v(&["QUEUED", "PAUSED"]), v(&["RUNNING"]))], "fall-through cases");
    assert_eq!(t("pause"), vec![(v(&["RUNNING"]), v(&["PAUSED"]))], "an earlier throw guards the write");
    assert_eq!(t("resume"), vec![(v(&["PAUSED"]), v(&["RUNNING"]))], "restores the state it saved while RUNNING");
    assert_eq!(t("finish"), vec![(v(&["RUNNING"]), v(&["DONE", "FAILED"]))], "equals() and a ternary");
    assert_eq!(t("reset"), vec![(v(&["*"]), v(&["QUEUED"]))], "no guard");
    assert_eq!(t("kill"), vec![(v(&["*"]), v(&["FAILED"]))], "a setter named for the field");
    assert!(m.transitions.iter().any(|t| t.initial && t.trigger == "new Job"));
    assert!(!m.transitions.iter().any(|t| t.write.file.contains("/src/test/")), "tests are not the app");
}

#[test]
fn a_route_with_two_handlers_is_at_the_first_every_time() {
    // By media type, as Spring allows: one endpoint, declared on lines 4 and 6.
    let java = r#"package shop;
@RestController
public class Products {
    @GetMapping(value = "/{name}", produces = "text/html")
    public String page() { return ""; }
    @GetMapping(value = "/{name}", produces = "application/json")
    public Product data() { return null; }
}
"#;
    // Unordered maps differ from one to the next, so a few runs would show it.
    for _ in 0..16 {
        let g = index_sources(&[("src/Products.java", java)], &[]).unwrap();
        let route = g.nodes.iter().find(|n| n.name == "GET /:name").unwrap();
        assert_eq!(route.locations[0].line, 4);
    }
}

#[test]
fn java_flow_from_spring_routes_events_and_schedules_to_writes() {
    let order = r#"
        package shop.domain;
        public class Order {
            private OrderState state;
            public Order() { this.state = OrderState.NEW; }
            public void pay() { if (state == OrderState.NEW) { state = OrderState.PAID; } }
            public void ship() { state = OrderState.SHIPPED; }
            public void expire() { state = OrderState.EXPIRED; }
        }
        enum OrderState { NEW, PAID, SHIPPED, EXPIRED }
    "#;
    let service = r#"
        package shop.service;
        import shop.domain.Order;
        public interface OrderService { Order pay(long id); }
        class DefaultOrderService implements OrderService {
            private final OrderRepository orders;
            private final ApplicationEventPublisher events;
            public Order pay(long id) {
                Order order = orders.find(id);
                order.pay();
                events.publishEvent(new OrderPaid(id));
                return order;
            }
            public Order create() { return new Order(); }
            @EventListener
            public void onPaid(OrderPaid paid) { Order o = orders.find(paid.id()); o.ship(); }
            @Scheduled(fixedRate = 60000)
            public void sweep() { for (Order o : orders.stale()) { o.expire(); } }
        }
        record OrderPaid(long id) {}
    "#;
    let web = r#"
        package shop.web;
        import shop.service.OrderService;
        @RestController
        @RequestMapping("/api/orders")
        class OrderController {
            private final OrderService service;
            @PostMapping("/{id}/pay")
            Order pay(@PathVariable long id) { return service.pay(id); }
            @RequestMapping(path = "/{id:\\d+}", method = RequestMethod.GET)
            Order get(@PathVariable long id) { return null; }
        }
    "#;
    let client = r#"export const pay = (id: string) => fetch(`/api/orders/${id}/pay`, { method: "POST" });"#;
    let g = index_sources(
        &[
            ("core/src/main/java/shop/domain/Order.java", order),
            ("core/src/main/java/shop/service/OrderService.java", service),
            ("core/src/main/java/shop/web/OrderController.java", web),
            ("web/api.ts", client),
        ],
        &[],
    )
    .unwrap();
    let edge = |kind: &str, from: &str, to: &str| {
        g.edges.iter().any(|e| format!("{:?}", e.kind).eq_ignore_ascii_case(kind) && e.from.ends_with(from) && e.to.ends_with(to))
    };
    assert!(edge("serves", "endpoint:http:POST /api/orders/:id/pay", "OrderController.java:OrderController.pay"), "route with class prefix");
    assert!(g.nodes.iter().any(|n| n.id == "endpoint:http:GET /api/orders/:id"), "regex path variable and method=");
    assert!(
        edge("calls", "OrderController.java:OrderController.pay", "OrderService.java:DefaultOrderService.pay"),
        "through the interface to its implementation"
    );
    assert!(edge("calls", "OrderService.java:DefaultOrderService.pay", "Order.java:Order.pay"), "a local's declared type");
    assert!(edge("requests", "OrderService.java:DefaultOrderService.pay", "endpoint:event:OrderPaid"), "publishEvent");
    assert!(edge("serves", "endpoint:event:OrderPaid", "OrderService.java:DefaultOrderService.onPaid"), "@EventListener by parameter type");
    assert!(edge("calls", "OrderService.java:DefaultOrderService.onPaid", "Order.java:Order.ship"));
    assert!(edge("serves", "endpoint:schedule:DefaultOrderService.sweep", "OrderService.java:DefaultOrderService.sweep"), "@Scheduled");
    assert!(edge("calls", "OrderService.java:DefaultOrderService.sweep", "Order.java:Order.expire"), "an enhanced-for variable's type");
    assert!(edge("calls", "OrderService.java:DefaultOrderService.create", "Order.java:Order.new Order"), "a constructor that sets the state");
    assert!(!g.nodes.iter().any(|n| n.id.ends_with("OrderService.java:DefaultOrderService.find")), "calls that reach no state are dropped");
    assert!(edge("requests", "web/api.ts:pay", "endpoint:http:POST /api/orders/:id/pay"), "a TypeScript client reaches the Spring route");
}

#[test]
fn java_jpa_defaults_and_pre_persist_are_initial_states() {
    let entity = r#"
        package shop;
        enum Status { DRAFT, OPEN, CLOSED }
        enum Stage { NEW, DONE }
        enum Kind { A, B }
        @Entity
        class Ticket {
            @ColumnDefault("'OPEN'") @Enumerated(EnumType.STRING) private Status status;
            @Column(columnDefinition = "varchar(8) DEFAULT 'NEW'") private Stage stage;
            private Kind kind;
            @PrePersist void onCreate() { if (kind == null) kind = Kind.A; }
            void close() { status = Status.CLOSED; stage = Stage.DONE; kind = Kind.B; }
        }
    "#;
    let g = index_sources(&[("src/main/java/shop/Ticket.java", entity)], &[]).unwrap();
    assert_eq!(initial(machine(&g, "Status")), vec!["OPEN"], "@ColumnDefault");
    assert_eq!(initial(machine(&g, "Stage")), vec!["NEW"], "columnDefinition default");
    let kind = machine(&g, "Kind");
    assert_eq!(initial(kind), vec!["A"], "@PrePersist creates");
    assert!(kind.transitions.iter().any(|t| t.initial && t.trigger == "onCreate"));
}

#[test]
fn java_routes_and_topics_named_by_constants_and_split_by_service() {
    let paths = r#"
        package shop.api;
        public interface Paths { String API = "/api"; String ORDERS = API + "/orders"; }
    "#;
    let topics = r#"
        package shop.api;
        public final class Topics { public static final String PAID = "orders.paid"; private Topics() {} }
    "#;
    let order = r#"
        package shop.order;
        import shop.api.Paths;
        import static shop.api.Topics.PAID;
        enum State { NEW, PAID }
        class Order { State state; void pay() { state = State.PAID; } }
        @RestController @RequestMapping(Paths.ORDERS)
        class OrderController {
            KafkaTemplate<String, String> kafka;
            @GetMapping("/{id}") Order get() { return null; }
            @PostMapping(Paths.API + "/pay") void pay() { kafka.send(PAID, "x"); }
        }
    "#;
    let billing = r#"
        package shop.billing;
        import shop.api.Topics;
        import shop.order.Order;
        @RestController @RequestMapping("/api/orders")
        class BillingController {
            @GetMapping("/{id}") Object get() { return null; }
            @KafkaListener(topics = Topics.PAID) void onPaid(Order order) { order.pay(); }
        }
    "#;
    let g = index_sources(
        &[
            ("api/src/main/java/shop/api/Paths.java", paths),
            ("api/src/main/java/shop/api/Topics.java", topics),
            ("order-service/src/main/java/shop/order/Order.java", order),
            ("billing-service/src/main/java/shop/billing/BillingController.java", billing),
        ],
        &[],
    )
    .unwrap();
    let ids: Vec<&str> = g.nodes.iter().filter(|n| n.id.starts_with("endpoint:")).map(|n| n.id.as_str()).collect();
    assert!(ids.contains(&"endpoint:http:order-service:GET /api/orders/:id"), "{ids:?}");
    assert!(ids.contains(&"endpoint:http:billing-service:GET /api/orders/:id"), "one path in two services stays two routes");
    assert!(ids.contains(&"endpoint:http:order-service:POST /api/orders/api/pay"), "a constant joined with a literal, under the class prefix");
    assert!(ids.contains(&"endpoint:topic:orders.paid"), "a listener topic held in a constant");
    assert!(
        g.edges.iter().any(|e| e.to == "endpoint:topic:orders.paid" && e.from.ends_with("Order.java:OrderController.pay")),
        "a statically imported topic: one file's two `pay` methods stay apart"
    );
    let named = g.nodes.iter().find(|n| n.id == "endpoint:http:billing-service:GET /api/orders/:id").unwrap();
    assert_eq!(named.name, "GET /api/orders/:id (billing-service)");
}

#[test]
fn java_initial_states_from_liquibase_and_flyway() {
    let entity = r#"
        package shop;
        enum Status { DRAFT, OPEN, CLOSED }
        enum Stage { NEW, DONE }
        enum Kind { A, B }
        @Entity @Table(name = "jhi_ticket")
        class Ticket {
            @Enumerated(EnumType.STRING) @Column(name = "ticket_status") private Status status;
            @Enumerated private Kind kind;
            void close() { status = Status.CLOSED; kind = Kind.B; }
        }
        @Entity
        class WorkItem { @Enumerated(EnumType.STRING) private Stage currentStage; void done() { currentStage = Stage.DONE; } }
    "#;
    let changelog = r#"<databaseChangeLog><changeSet id="1" author="x">
        <createTable tableName="jhi_ticket">
          <column name="ticket_status" type="varchar(16)" defaultValue="OPEN"/>
          <column name="kind" type="integer" defaultValueNumeric="1"/>
        </createTable></changeSet></databaseChangeLog>"#;
    let flyway = "CREATE TABLE work_item (id bigint, current_stage varchar(8) NOT NULL DEFAULT 'NEW');";
    let g = index_sources(
        &[
            ("src/main/java/shop/Ticket.java", entity),
            ("src/main/resources/config/liquibase/changelog/0001_ticket.xml", changelog),
            ("src/main/resources/db/migration/V1__work.sql", flyway),
        ],
        &[],
    )
    .unwrap();
    assert_eq!(initial(machine(&g, "Status")), vec!["OPEN"], "@Table and @Column names");
    assert_eq!(initial(machine(&g, "Kind")), vec!["B"], "an ordinal default");
    assert_eq!(initial(machine(&g, "Stage")), vec!["NEW"], "snake-case table and column");
}

#[test]
fn java_table_and_column_names_from_nested_constants() {
    let names = r#"
        package shop.common;
        public final class DataDictionary {
            public static final class Table {
                public static final class Job {
                    public static final String NAME = "reprocess_job";
                    public static final class Column { public static final String STATUS = "job_status"; }
                }
                public static final class Other {
                    public static final class Column { public static final String STATUS = "other_status"; }
                }
            }
        }
    "#;
    let job = r#"
        package shop.jobs;
        import shop.common.DataDictionary;
        enum JobStatus { QUEUED, SCHEDULED, DONE }
        @Entity @Table(name = DataDictionary.Table.Job.NAME, schema = "synthesis")
        class Job {
            @Enumerated(EnumType.STRING) @Column(name = DataDictionary.Table.Job.Column.STATUS) private JobStatus status;
            void done() { status = JobStatus.DONE; }
        }
    "#;
    let changelog = r#"<databaseChangeLog><changeSet id="1"><sql>
        CREATE TABLE synthesis.reprocess_job (id bigint, job_status VARCHAR(20) NOT NULL DEFAULT 'SCHEDULED');
    </sql></changeSet></databaseChangeLog>"#;
    let g = index_sources(
        &[
            ("src/main/java/shop/common/DataDictionary.java", names),
            ("src/main/java/shop/jobs/Job.java", job),
            ("src/main/resources/db/changelog/ddl/001-job.xml", changelog),
        ],
        &[],
    )
    .unwrap();
    assert_eq!(initial(machine(&g, "JobStatus")), vec!["SCHEDULED"], "Column is one of several nested classes so named");
}

#[test]
fn java_holders_have_a_data_shape() {
    let src = r#"
        package shop;
        import java.util.*;
        enum OrderState { NEW, PAID }
        enum Channel { WEB, STORE }
        @MappedSuperclass abstract class Audited { private Instant createdAt; private String createdBy; }
        record Money(BigDecimal amount, String currency) {}
        class Line { private String sku; private int quantity; private Order order; }
        @Entity class Order extends Audited {
            public static final String TABLE = "orders";
            @Id private Long id;
            private OrderState state;
            private Channel channel;
            private Money total;
            private List<Line> lines = new ArrayList<>();
            private Map<String, String> tags;
            private Optional<String> note;
            @Nullable private Customer customer;
            @Transient private boolean dirty;
            private byte[] receipt;
            void pay() { state = OrderState.PAID; }
        }
    "#;
    let g = index_sources(&[("src/main/java/shop/Order.java", src)], &[]).unwrap();
    let m = machine(&g, "OrderState");
    let shape = m.shapes.first().expect("a shape for the Order entity");
    assert_eq!(shape.owner, "Order");
    let props = shape.schema["properties"].as_object().unwrap();
    let keys: Vec<&str> = props.keys().map(String::as_str).collect();
    for k in ["createdAt", "createdBy", "id", "state", "channel", "total", "lines", "tags", "note", "customer", "receipt"] {
        assert!(keys.contains(&k), "{k} in {keys:?}");
    }
    assert!(!keys.contains(&"TABLE") && !keys.contains(&"dirty"), "static and @Transient fields are not stored");
    assert_eq!(props["state"]["enum"], serde_json::json!(["NEW", "PAID"]));
    assert_eq!(props["id"]["type"], "number");
    assert_eq!(props["createdAt"]["type"], "string", "superclass fields come first");
    assert_eq!(props["total"]["properties"]["amount"]["type"], "number", "a record expands");
    assert_eq!(props["lines"]["type"], "array");
    assert_eq!(props["lines"]["items"]["properties"]["quantity"]["type"], "number");
    assert!(props["lines"]["items"]["properties"]["order"].get("properties").is_none(), "a class does not expand inside itself");
    assert_eq!(props["receipt"]["type"], "string");
    let mut optional = shape.optional_fields.clone();
    optional.sort();
    assert_eq!(optional, vec!["customer", "note"]);
    assert_eq!(shape.examples["*"]["state"], "NEW");
}

#[test]
fn java_repository_updates_are_transitions() {
    let entity = r#"
        package shop;
        public enum JobStatus { PENDING, RUNNING, DONE, FAILED }
        @Entity(name = "job") class Job { private JobStatus status = JobStatus.PENDING; }
    "#;
    let repo = r#"
        package shop;
        interface JobRepository extends JpaRepository<Job, UUID> {
            @Modifying
            @Query("UPDATE job j SET j.status = :newStatus, j.updatedAt = :now "
                    + "WHERE j.id = :id AND j.status = :expectedStatus")
            int move(@Param("id") UUID id, @Param("expectedStatus") JobStatus expectedStatus,
                    @Param("newStatus") JobStatus newStatus, @Param("now") Date now);
            @Modifying @Query("UPDATE job j SET j.status = shop.JobStatus.PENDING WHERE j.status IN :stuck")
            int reset(@Param("stuck") List<JobStatus> stuck);
        }
    "#;
    let service = r#"
        package shop;
        class Jobs {
            private final JobRepository jobs;
            void start(UUID id) { jobs.move(id, JobStatus.PENDING, JobStatus.RUNNING, new Date()); }
            void finish(UUID id, JobStatus result) { jobs.move(id, JobStatus.RUNNING, result, new Date()); }
            void sweep() { jobs.reset(List.of(JobStatus.RUNNING, JobStatus.FAILED)); }
        }
        class Mailer {
            void finish(UUID id, JobStatus result) {}
            void send(UUID id) { finish(id, JobStatus.PENDING); }
        }
        class Worker {
            private final Jobs jobs;
            void run(UUID id) {
                JobStatus outcome;
                try { work(); outcome = JobStatus.DONE; } catch (Exception e) { outcome = JobStatus.FAILED; }
                jobs.finish(id, outcome);
            }
        }
    "#;
    let g = index_sources(
        &[("src/main/java/shop/Job.java", entity), ("src/main/java/shop/JobRepository.java", repo), ("src/main/java/shop/Jobs.java", service)],
        &[],
    )
    .unwrap();
    let m = machine(&g, "JobStatus");
    let t = |trigger: &str| -> Vec<(Vec<String>, Vec<String>)> {
        m.transitions.iter().filter(|t| t.trigger == trigger).map(|t| (t.from.clone(), t.to.clone())).collect()
    };
    let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(t("start"), vec![(v(&["PENDING"]), v(&["RUNNING"]))], "SET and WHERE parameters bound by @Param");
    assert_eq!(
        t("finish"),
        vec![(v(&["RUNNING"]), v(&["DONE", "FAILED"]))],
        "a parameter followed to a caller's local, not to Mailer.finish's caller"
    );
    assert_eq!(t("sweep"), vec![(v(&["FAILED", "RUNNING"]), v(&["PENDING"]))], "a literal SET and an IN list");
}

#[test]
fn java_string_fields_written_from_a_closed_set_are_states() {
    let entity = r#"
        package shop;
        @Entity class Upload {
            public static final String RECEIVED = "received";
            private String status;
            private String stage = "new";
            private String label;
        }
        class Report { private String status; }
        class Address { private String state; }
    "#;
    let repo = r#"
        package shop;
        interface UploadRepository extends JpaRepository<Upload, UUID> {
            @Modifying @Query("UPDATE Upload u SET u.status = :status WHERE u.id = :id")
            void setStatus(@Param("id") UUID id, @Param("status") String status);
            @Modifying @Query("UPDATE Upload u SET u.status = CASE WHEN u.errors > 0 THEN 'failed' ELSE 'done' END WHERE u.id = :id AND u.status = 'checking'")
            int settle(@Param("id") UUID id);
        }
    "#;
    let service = r#"
        package shop;
        class Uploads {
            private final UploadRepository uploads;
            void open(HttpServletResponse response) {
                Upload u = new Upload();
                u.setStatus("pending");
                u.setLabel("x");
                response.setStatus(HttpServletResponse.SC_OK);
            }
            void receive(Upload u) {
                if (!"pending".equals(u.getStatus())) { throw new IllegalStateException(); }
                u.setStatus(Upload.RECEIVED);
                u.setStage("seen");
            }
            void check(UUID id, boolean quick) { uploads.setStatus(id, quick ? "checking" : "queued"); }
            void finish(UUID id) { uploads.settle(id); }
            Report report() { Report r = new Report(); r.setStatus("ok"); return r; }
            Report fail(Report r) { r.setStatus(r.getStatus()); return r; }
            void move(Address a) { a.setState("CA"); }
        }
    "#;
    let g = index_sources(
        &[
            ("src/main/java/shop/Upload.java", entity),
            ("src/main/java/shop/UploadRepository.java", repo),
            ("src/main/java/shop/Uploads.java", service),
        ],
        &[],
    )
    .unwrap();
    let m = machine(&g, "Upload.status");
    let states: Vec<&str> = m.states.iter().map(|s| s.value.as_str()).collect();
    assert_eq!(states, ["pending", "received", "checking", "queued", "done", "failed"], "the values written, in order");
    let t = |trigger: &str| -> Vec<(Vec<String>, Vec<String>)> {
        m.transitions.iter().filter(|t| t.trigger == trigger).map(|t| (t.from.clone(), t.to.clone())).collect()
    };
    let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(t("open"), vec![(v(&[]), v(&["pending"]))], "a literal set on a new object is a create");
    assert_eq!(t("receive"), vec![(v(&["pending"]), v(&["received"]))], "a String constant, guarded by an early exit");
    assert_eq!(t("check"), vec![(v(&["*"]), v(&["checking", "queued"]))], "a String parameter of an UPDATE, both sides of a ternary");
    assert_eq!(t("finish"), vec![(v(&["checking"]), v(&["done", "failed"]))], "a CASE in SET, a literal in WHERE");
    let stage = machine(&g, "Upload.stage");
    assert_eq!(stage.states.iter().map(|s| s.value.as_str()).collect::<Vec<_>>(), ["new", "seen"], "a field initializer is the initial state");
    let names: Vec<&str> = g.state_machines.iter().map(|m| m.name.as_str()).collect();
    assert!(!names.contains(&"Upload.label"), "not named like a state");
    assert!(!names.contains(&"Report.status"), "only set when made, or from itself: a label, not a state");
    assert!(!names.contains(&"Address.state"), "one value is not a set of states");
}

#[test]
fn java_string_states_keep_to_their_class_and_table() {
    let src = r#"
        package shop;
        public enum State { NEW, DONE }
        class Labels { public static final String DONE = "finished"; }
        @Entity class Order { private State status = State.NEW; }
        @Entity @Table(name = "uploads") class Upload { private String status = "NEW"; }
        interface UploadRepository extends JpaRepository<Upload, UUID> {
            @Modifying @Query(value = "UPDATE public.uploads SET status = 'DONE' WHERE status = 'NEW'", nativeQuery = true)
            int finish(@Param("id") UUID id);
        }
        class Uploads {
            private final UploadRepository uploads;
            void label(Upload u) { u.setStatus(Labels.DONE); }
            void done(UUID id) { uploads.finish(id); }
        }
    "#;
    let g = index_sources(&[("src/main/java/shop/All.java", src)], &[]).unwrap();
    let upload = machine(&g, "Upload.status");
    let t: Vec<(&str, Vec<String>, Vec<String>)> = upload.transitions.iter().map(|t| (t.trigger.as_str(), t.from.clone(), t.to.clone())).collect();
    let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert!(t.contains(&("label", v(&["*"]), v(&["finished"]))), "the receiver's String field, not Order's enum: {t:?}");
    assert!(t.contains(&("done", v(&["NEW"]), v(&["DONE"]))), "a native UPDATE on the @Table name: {t:?}");
    let order = machine(&g, "State");
    assert!(order.transitions.iter().all(|t| t.trigger != "label" && t.trigger != "done"), "nothing lands on Order's enum");
}

#[test]
fn java_string_states_by_package_and_column() {
    let a = r#"
        package a;
        @Entity @Table(name = "uploads") public class Upload {
            @Column(name = "upload_status") private String status = "NEW";
        }
    "#;
    let b = r#"
        package b;
        @Entity public class Upload { private String status = "OPEN"; }
    "#;
    let service = r#"
        package svc;
        import a.Upload;
        interface UploadRepository extends JpaRepository<Upload, UUID> {
            @Modifying @Query(value = "UPDATE uploads SET upload_status = 'DONE' WHERE upload_status = 'SENT'", nativeQuery = true)
            int finish();
        }
        class Uploads {
            private final UploadRepository uploads;
            void send(Upload u) { u.setStatus("SENT"); }
            void done() { uploads.finish(); }
        }
    "#;
    let g =
        index_sources(&[("src/main/java/a/Upload.java", a), ("src/main/java/b/Upload.java", b), ("src/main/java/svc/Uploads.java", service)], &[])
            .unwrap();
    let ms: Vec<&StateMachine> = g.state_machines.iter().filter(|m| m.name == "Upload.status").collect();
    assert_eq!(ms.len(), 1, "b.Upload is never moved, so it is no machine");
    let t: Vec<(&str, Vec<String>, Vec<String>)> = ms[0].transitions.iter().map(|t| (t.trigger.as_str(), t.from.clone(), t.to.clone())).collect();
    let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert!(t.contains(&("send", v(&["*"]), v(&["SENT"]))), "the imported Upload, not b's: {t:?}");
    assert!(t.contains(&("done", v(&["SENT"]), v(&["DONE"]))), "a native UPDATE on the @Column name: {t:?}");
}

#[test]
fn python_enums_and_django_choices_are_machines() {
    let enums = r#"
from enum import StrEnum

class BaseEnum(StrEnum):
    pass

class JobStatus(BaseEnum):
    queued = "Queued"
    running = "Running"
    done = "Done"
    failed = "Failed"
"#;
    let models = r#"
from django.db import models
from sqlalchemy import Column, String
from .enums import JobStatus

STATES = (("open", "Open"), ("held", "Held"), ("shut", "Shut"))

class Job(Base):
    status = Column(String, default=JobStatus.queued)

class JobUpdate(BaseModel):
    status: JobStatus | None = None

class Ticket(models.Model):
    OPEN = "open"
    state = models.CharField(max_length=8, choices=STATES, default=OPEN)

    def hold(self):
        if self.state != self.OPEN:
            raise ValueError("not open")
        self.state = "held"

    def release(self):
        if self.state == "shut":
            return
        self.state = "open"

    def close(self, hard):
        if self.state not in ("open", "held"):
            raise ValueError()
        self.state = "shut" if hard else "held"
"#;
    let service = r#"
from .models import Job, JobUpdate, Ticket
from .enums import JobStatus

def start(job: Job):
    if job.status == JobStatus.queued:
        job.status = JobStatus.running

def finish(job_id, ok):
    outcome = JobStatus.done if ok else JobStatus.failed
    update(job_id, JobUpdate(status=outcome))

def open_ticket():
    return Ticket.objects.create(state="open")

def sweep():
    Ticket.objects.filter(state="held").update(state="shut")

def preview():
    sample = Ticket(state="shut")
    render(owner=sample)

jobs = {}

def run(job_id):
    if jobs[job_id]["status"] != JobStatus.queued:
        return
    jobs[job_id]["status"] = JobStatus.running
"#;
    let g = index_sources(
        &[
            ("app/enums.py", enums),
            ("app/models.py", models),
            ("app/service.py", service),
            ("app/tests/test_service.py", "def test(j):\n    j.status = JobStatus.done\n"),
        ],
        &[],
    )
    .unwrap();
    let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let t = |m: &StateMachine, trigger: &str| -> Vec<(Vec<String>, Vec<String>)> {
        m.transitions.iter().filter(|t| t.trigger == trigger).map(|t| (t.from.clone(), t.to.clone())).collect()
    };
    let job = machine(&g, "JobStatus");
    assert_eq!(values(job), ["queued", "running", "done", "failed"], "members of an enum built on a project base enum");
    assert_eq!(job.states.iter().filter(|s| s.initial).map(|s| s.value.as_str()).collect::<Vec<_>>(), ["queued"], "a column default");
    assert_eq!(t(job, "start"), vec![(v(&["queued"]), v(&["running"]))], "a typed parameter, guarded by ==");
    assert_eq!(t(job, "finish"), vec![(v(&["*"]), v(&["done", "failed"]))], "an Update payload is a move, its value a ternary local");
    assert!(t(job, "test").is_empty(), "tests are skipped");
    assert_eq!(t(job, "run"), vec![(v(&["queued"]), v(&["running"]))], "a dict entry, read and written by key");

    let ticket = machine(&g, "Ticket.state");
    assert_eq!(values(ticket), ["open", "held", "shut"], "literal choices");
    assert_eq!(t(ticket, "hold"), vec![(v(&["open"]), v(&["held"]))], "an early raise on != a class constant");
    assert_eq!(t(ticket, "release"), vec![(v(&["held", "open"]), v(&["open"]))], "an early return on == leaves every other state");
    assert_eq!(t(ticket, "close"), vec![(v(&["held", "open"]), v(&["held", "shut"]))], "not in, and a ternary");
    assert_eq!(t(ticket, "open_ticket"), vec![(v(&[]), v(&["open"]))], "objects.create is a create");
    assert_eq!(t(ticket, "sweep"), vec![(v(&["held"]), v(&["shut"]))], "a filtered queryset update");
    assert!(t(ticket, "preview").is_empty(), "a model never stored is a stand-in");
}

#[test]
fn python_guards_and_machines_stay_with_their_object() {
    let a = r#"
from enum import Enum

class Status(Enum):
    A = "a"
    B = "b"

class Job:
    status: Status = Status.A

class Other:
    pass

def loop(job: Job, flag):
    s = Status.A
    s = s if flag else Status.B
    job.status = s

def other_guard(job: Job, other: Job):
    if other.status == Status.A:
        job.status = Status.B

def rewrite(job: Job):
    if job.status == Status.A:
        job.status = Status.B
        job.status = Status.A

def unrelated(obj: Other):
    obj.status = Status.B
"#;
    let b = r#"
from enum import Enum
from a import Job

class Status(Enum):
    A = "different_a"
    B = "different_b"

def lookalike(job: Job):
    job.status = Status.B
"#;
    let g = index_sources(&[("a.py", a), ("b.py", b)], &[]).unwrap();
    let m = g.state_machines.iter().find(|m| m.name == "Status" && !m.transitions.is_empty()).expect("a.Status");
    let t: Vec<(&str, Vec<String>, Vec<String>)> = m.transitions.iter().map(|t| (t.trigger.as_str(), t.from.clone(), t.to.clone())).collect();
    let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert!(t.iter().all(|x| x.0 != "loop"), "a local defined through itself is unknown, not a crash: {t:?}");
    assert!(t.contains(&("other_guard", v(&["*"]), v(&["B"]))), "a guard on another object says nothing: {t:?}");
    assert!(t.contains(&("rewrite", v(&["A"]), v(&["B"]))), "{t:?}");
    assert!(t.contains(&("rewrite", v(&["*"]), v(&["A"]))), "a guard before an earlier write is stale: {t:?}");
    assert!(t.iter().all(|x| x.0 != "unrelated"), "a known class without the field takes no write: {t:?}");
    assert!(t.iter().all(|x| x.0 != "lookalike"), "b.Status is another enum: {t:?}");
}

#[test]
fn python_objects_from_functions_that_return_a_model_are_written() {
    let models = r#"
from sqlalchemy import Column, Integer, String

class Order(Base):
    __tablename__ = "orders"
    id = Column(Integer, primary_key=True)
    status = Column(String(50), default="pending", nullable=False)
"#;
    let crud = r#"
from typing import Optional
from .models import Order

def create_order(session, product_id) -> Order:
    new_order = Order(product_id=product_id, status="confirmed")
    session.add(new_order)
    return new_order

def get_order_by_id(order_id: int, session) -> Order:
    return session.query(Order).filter(Order.id == order_id).first()

def find(order_id, session) -> Optional["Order"]:
    return None

def recent(session) -> list[Order]:
    return []

def cancel_order(order_id: int, session) -> Order:
    order = get_order_by_id(order_id, session)
    order.status = "cancelled"
    session.commit()
    return order
"#;
    let services = r#"
from order import crud
from order.crud import find, recent

def ship(order_id, session):
    order = crud.get_order_by_id(order_id, session)
    if order.status != "confirmed":
        return
    order.status = "shipped"

def hold(order_id, session):
    order = find(order_id, session)
    order.status = "held"

def archive(session):
    orders = recent(session)
    orders.status = "archived"
"#;
    let g = index_sources(&[("order/models.py", models), ("order/crud.py", crud), ("order/services.py", services)], &[]).unwrap();
    let m = machine(&g, "Order.status");
    let t: Vec<(&str, Vec<String>, Vec<String>)> = m.transitions.iter().map(|t| (t.trigger.as_str(), t.from.clone(), t.to.clone())).collect();
    let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert!(t.contains(&("create_order", v(&[]), v(&["confirmed"]))), "{t:?}");
    assert!(t.contains(&("cancel_order", v(&["*"]), v(&["cancelled"]))), "a function in the same file: {t:?}");
    assert!(t.contains(&("ship", v(&["confirmed"]), v(&["shipped"]))), "a function of an imported module: {t:?}");
    assert!(t.contains(&("hold", v(&["*"]), v(&["held"]))), "imported by name, Optional of a quoted class: {t:?}");
    assert!(t.iter().all(|t| t.0 != "archive"), "a list of orders is not an order: {t:?}");
}

#[test]
fn python_str_fields_written_from_a_closed_set_are_states() {
    let src = r#"
from sqlalchemy import Column, String
from sqlalchemy.orm import Mapped, mapped_column

DONE = "done"

class Run(Base):
    status = Column(String, default="queued")
    job_state: Mapped[str] = mapped_column(String(16))
    label = Column(String)

class Result:
    status: str = "ok"

class Address:
    state: str

class Named(Base):
    status = Column("status", String(16), default="new")
    phase: Optional[str] = None

class Bag:
    status: list[str]

def advance(n: Named):
    n.status = "open"
    n.phase = "a"

def close(n: Named, b: Bag, obj, ok):
    n.status = "shut"
    n.phase = "b"
    b.status = "one"
    b.status = "two"
    obj.status = "running" if ok else "done"

def start(run: Run):
    if run.status != "queued":
        raise ValueError()
    run.status = "running"

def finish(run: Run, ok):
    run.status = DONE if ok else "failed"
    run.label = "x"

def report():
    r = Result()
    r.status = "partial"
    return r

def move(a: Address):
    a.state = "CA"
"#;
    let g = index_sources(&[("app/runs.py", src)], &[]).unwrap();
    let m = machine(&g, "Run.status");
    assert_eq!(values(m), ["queued", "running", "done", "failed"], "the default, then the values written in order");
    let t: Vec<(&str, Vec<String>, Vec<String>)> = m.transitions.iter().map(|t| (t.trigger.as_str(), t.from.clone(), t.to.clone())).collect();
    let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert!(t.contains(&("start", v(&["queued"]), v(&["running"]))), "{t:?}");
    assert!(t.contains(&("finish", v(&["*"]), v(&["done", "failed"]))), "a module constant and a literal: {t:?}");
    let names: Vec<&str> = g.state_machines.iter().map(|m| m.name.as_str()).collect();
    assert!(!names.contains(&"Run.label"), "not named like a state");
    assert!(!names.contains(&"Run.job_state"), "never written");
    assert!(!names.contains(&"Result.status"), "only set when made: a label, not a state");
    assert!(!names.contains(&"Address.state"), "one value is not a set of states");
    assert_eq!(values(machine(&g, "Named.status")), ["new", "open", "shut"], "a named Column with a sized String");
    assert_eq!(values(machine(&g, "Named.phase")), ["a", "b"], "Optional[str]");
    assert!(!names.contains(&"Bag.status"), "a list of strings is not a state");
    assert!(m.transitions.iter().all(|t| t.trigger != "close"), "an object of unknown class takes no write on a str field");
}

#[test]
fn python_flow_from_routes_tasks_and_schedules_to_writes() {
    let models = r#"
from enum import Enum

class Status(str, Enum):
    NEW = "new"
    PAID = "paid"
    SHIPPED = "shipped"
    EXPIRED = "expired"

class Order:
    status: Status

    def __init__(self):
        self.status = Status.NEW

    def pay(self):
        self.status = Status.PAID

    def ship(self):
        self.status = Status.SHIPPED

    def expire(self):
        self.status = Status.EXPIRED
"#;
    let service = r#"
from shop.models import Order

class OrderService:
    def pay(self, order: Order):
        order.pay()
        ship_order.delay(order.id)

    def create(self):
        return Order()

def lookup(id):
    return None

@shared_task
def ship_order(id):
    order = Order()
    order.ship()

@app.task(name="orders.sweep")
def sweep():
    for o in []:
        lookup(o)
    expire_all()

def expire_all():
    Order().expire()
"#;
    let api = r#"
from fastapi import APIRouter, Depends
from shop.service import OrderService, expire_all

router = APIRouter(prefix="/orders")

@router.post("/{order_id}/pay")
def pay(order_id: int, service: OrderService = Depends()):
    service.pay(None)

@router.post("/sweep")
def sweep_now(background_tasks: BackgroundTasks):
    background_tasks.add_task(expire_all)

@router.api_route("/new", methods=["PUT", "POST"])
def create(service: OrderService = Depends()):
    return service.create()
"#;
    let main = r#"
from fastapi import FastAPI
from shop import api

app = FastAPI()
app.include_router(api.router, prefix="/api")
"#;
    let flask = r#"
from flask import Blueprint
from shop.service import expire_all

bp = Blueprint("admin", __name__, url_prefix="/admin")

@bp.route("/expire/<int:id>", methods=["POST"])
def expire(id):
    expire_all()
"#;
    let flask_app = r#"
from flask import Flask
from shop.admin import bp

app = Flask(__name__)
app.register_blueprint(bp, url_prefix="/v1")
"#;
    let views = r#"
from django.views import View
from shop.models import Order
from shop.service import expire_all

class ExpireView(View):
    def post(self, request):
        expire_all()

def ship(request, pk):
    from shop.service import OrderService
    OrderService().pay(None)

def cancel(request, pk, order: Order | None = None):
    order.expire()

def expire_one(request, pk):
    order = get_object_or_404(Order, pk=pk)
    order.expire()

def expire_many(request):
    for order in Order.objects.filter(status="paid"):
        order.expire()
"#;
    let app_urls = r#"
from django.urls import path
from shop import views

one = [
    re_path(r"^cancel/$", views.cancel),
    path("expire/", views.expire_one),
]

urlpatterns = [
    path("expire/", views.ExpireView.as_view()),
    path("<int:pk>/ship/", views.ship),
    path("<int:pk>/", include(one)),
]
urlpatterns += [path("expire-all/", views.expire_many)]
"#;
    let root_urls = r#"
from django.urls import include, path

base = "shop/"

urlpatterns = [path(f"{base}", include("shop.urls"))]
"#;
    let beat = r#"
app.conf.beat_schedule = {
    "sweep-every-hour": {"task": "orders.sweep", "schedule": crontab(minute=0)},
}
"#;
    let g = index_sources(
        &[
            ("shop/models.py", models),
            ("shop/service.py", service),
            ("shop/api.py", api),
            ("shop/main.py", main),
            ("shop/admin.py", flask),
            ("shop/web.py", flask_app),
            ("shop/views.py", views),
            ("shop/urls.py", app_urls),
            ("site/urls.py", root_urls),
            ("site/celery.py", beat),
        ],
        &[],
    )
    .unwrap();
    let edge = |kind: &str, from: &str, to: &str| {
        g.edges.iter().any(|e| format!("{:?}", e.kind).eq_ignore_ascii_case(kind) && e.from.ends_with(from) && e.to.ends_with(to))
    };
    let all: Vec<String> = g.edges.iter().map(|e| format!("{:?} {} -> {}", e.kind, e.from, e.to)).collect();
    assert!(edge("serves", "endpoint:http:POST /api/orders/:order_id/pay", "shop/api.py:pay"), "router prefix under include_router: {all:#?}");
    assert!(edge("serves", "endpoint:http:PUT /api/orders/new", "shop/api.py:create"), "api_route methods");
    assert!(edge("calls", "shop/api.py:sweep_now", "shop/service.py:expire_all"), "a background task");
    assert!(edge("calls", "shop/api.py:pay", "shop/service.py:OrderService.pay"), "a Depends() parameter's class");
    assert!(edge("calls", "shop/service.py:OrderService.pay", "shop/models.py:Order.pay"), "an annotated parameter");
    assert!(edge("calls", "shop/service.py:OrderService.create", "shop/models.py:Order.__init__"), "a constructor that sets the state");
    assert!(edge("requests", "shop/service.py:OrderService.pay", "endpoint:topic:shop.service.ship_order"), ".delay queues the task");
    assert!(edge("serves", "endpoint:topic:shop.service.ship_order", "shop/service.py:ship_order"), "@shared_task");
    assert!(edge("calls", "shop/service.py:ship_order", "shop/models.py:Order.ship"), "a local made from a class");
    assert!(edge("serves", "endpoint:schedule:orders.sweep", "shop/service.py:sweep"), "a beat schedule: {all:#?}");
    assert!(edge("calls", "shop/service.py:sweep", "shop/service.py:expire_all"));
    assert!(edge("serves", "endpoint:http:POST /v1/expire/:id", "shop/admin.py:expire"), "register_blueprint's url_prefix replaces the blueprint's");
    assert!(edge("serves", "endpoint:http:POST /shop/expire", "shop/views.py:ExpireView.post"), "a Django class view through include()");
    assert!(edge("serves", "endpoint:http:* /shop/:pk/ship", "shop/views.py:ship"), "a Django function view");
    assert!(edge("serves", "endpoint:http:* /shop/:pk/cancel", "shop/views.py:cancel"), "include() of a list, re_path anchors: {all:#?}");
    assert!(edge("serves", "endpoint:http:* /shop/expire-all", "shop/views.py:expire_many"), "urlpatterns +=");
    assert!(edge("calls", "shop/views.py:cancel", "shop/models.py:Order.expire"), "an optional annotated parameter");
    assert!(edge("calls", "shop/views.py:expire_one", "shop/models.py:Order.expire"), "get_object_or_404");
    assert!(edge("calls", "shop/views.py:expire_many", "shop/models.py:Order.expire"), "a loop over a manager query");
    assert!(!g.nodes.iter().any(|n| n.id.ends_with("service.py:lookup")), "calls that reach no state are dropped");
}

#[test]
fn python_routes_through_view_registries_and_property_dispatch() {
    let models = r#"
from enum import Enum

class Status(str, Enum):
    DRAFT = "draft"
    REVIEW = "review"
    LIVE = "live"

class Page:
    status: Status

    def submit(self):
        self.status = Status.REVIEW

    def publish(self):
        self.status = Status.LIVE
"#;
    let generic = r#"
from django.views import View

class BaseAction(View):
    def post(self, request):
        return self.page.publish()

class Action:
    def run(self):
        pass
"#;
    let views = r#"
from app.views import generic
from app.models import Page

class Action(generic.BaseAction):
    pass

class EditView(View):
    @property
    def chosen(self):
        if self.request.POST.get("submit"):
            return ("submit", self.submit_action)
        return ("save", self.save_action)

    @property
    def action_method(self):
        audit = self.delete_action
        return self.chosen[1]

    def post(self, request):
        return self.action_method()

    def submit_action(self):
        self.page.submit()

    def save_action(self):
        pass

    def delete_action(self):
        self.page.publish()

class QuickEditView(EditView):
    def submit_action(self):
        self.page.publish()

    def post(self, request):
        return self.action_method()
"#;
    let viewsets = r#"
from app.views.pages import Action, EditView

class BaseViewSet:
    edit_view = Action

class PageViewSet(BaseViewSet):
    edit_view_class = EditView
    action_view_class = Action

    def construct_view(self, cls):
        return cls.as_view(model=self.model)

    @property
    def edit_view(self):
        return self.construct_view(self.edit_view_class)

    @property
    def action_view(self):
        return self.construct_view(self.action_view_class)

    @property
    def views(self):
        return {"edit": self.edit_view, "action": self.action_view}

class PageViewSetRegistry:
    def as_view(self, name, page_id_kwarg=None):
        pass

registry = PageViewSetRegistry()
other = make_registry()
"#;
    let urls = r#"
from django.urls import path
from app.viewsets import registry, other

urlpatterns = [
    path("<int:page_id>/edit/", registry.as_view("edit", page_id_kwarg="page_id")),
    path("<int:page_id>/action/", registry.as_view("action", page_id_kwarg="page_id")),
    path("other/<int:page_id>/edit/", other.as_view("edit")),
]
"#;
    let g = index_sources(
        &[
            ("app/models.py", models),
            ("app/views/generic.py", generic),
            ("app/views/pages.py", views),
            ("app/viewsets.py", viewsets),
            ("app/urls.py", urls),
        ],
        &[],
    )
    .unwrap();
    let edge = |kind: &str, from: &str, to: &str| {
        g.edges.iter().any(|e| format!("{:?}", e.kind).eq_ignore_ascii_case(kind) && e.from.ends_with(from) && e.to.ends_with(to))
    };
    let all: Vec<String> = g.edges.iter().map(|e| format!("{:?} {} -> {}", e.kind, e.from, e.to)).collect();
    assert!(edge("serves", "POST /:page_id/edit", "app/views/pages.py:EditView.post"), "a view the registry picks by name: {all:#?}");
    assert!(edge("serves", "POST /:page_id/action", "app/views/generic.py:BaseAction.post"), "a base named through its module: {all:#?}");
    assert!(
        edge("calls", "app/views/pages.py:EditView.post", "app/views/pages.py:EditView.submit_action"),
        "a method the property returns: {all:#?}"
    );
    assert!(edge("calls", "app/views/generic.py:BaseAction.post", "app/models.py:Page.publish"), "{all:#?}");
    assert!(!edge("serves", "POST /:page_id/edit", "app/views/generic.py:BaseAction.post"), "the subclass's property hides the base attribute");
    assert!(
        !edge("calls", "app/views/pages.py:EditView.post", "app/views/pages.py:EditView.delete_action"),
        "a reference the property does not return"
    );
    assert!(edge("calls", "app/views/pages.py:QuickEditView.post", "app/views/pages.py:QuickEditView.submit_action"), "the receiver's override");
    assert!(!edge("calls", "app/views/pages.py:QuickEditView.post", "app/views/pages.py:EditView.submit_action"), "not the base method");
    assert!(!g.nodes.iter().any(|n| n.id.contains("other/:page_id/edit")), "a registry no class owns stays unresolved");
}

#[test]
fn python_flow_mounts_receivers_and_signatures() {
    let models = r#"
from enum import Enum

class Status(Enum):
    OPEN = "open"
    DONE = "done"

class Ticket:
    status: Status

    def finish(self):
        self.status = Status.DONE

    def reopen(self):
        self.status = Status.OPEN
"#;
    let notes = r#"
class Note:
    def finish(self):
        pass

    def reopen(self):
        pass
"#;
    let api = r#"
from fastapi import APIRouter
from shop.models import Ticket
from shop.notes import Note

parent = APIRouter(prefix="/api")
child = APIRouter(prefix="/tickets")
parent.include_router(child)

@child.post("/{id}/done")
def done(id):
    t = Ticket()
    t = Note()
    t.finish()

@child.post("/{id}/close")
def close(id):
    current_ticket = lookup(id)
    current_ticket.finish()
    note = lookup(id)
    note.finish()

def lookup(id):
    return None

@child.post("/{id}/finish")
def finish_it(id):
    ticket = lookup(id)
    ticket.finish()

class Payload:
    def __init__(self):
        self.ticket = {}

    def update(self, other):
        self.ticket.finish()

@child.post("/{id}/merge")
def merge(id, response):
    ticket = {}
    ticket.finish()
    response.ticket.finish()

@child.post("/{id}/again")
def again(id):
    t = Note()
    def inner():
        t = Ticket()
    t = Ticket()
    t.reopen()
"#;
    let flask = r#"
from flask import Blueprint, Flask
from shop.models import Ticket

bp = Blueprint("t", __name__, url_prefix="/default")
plain = Blueprint("p", __name__, url_prefix="/plain")
app = Flask(__name__)
app.register_blueprint(bp, url_prefix="/custom")
app.register_blueprint(plain)

@bp.route("/close", methods=["POST"])
def close():
    Ticket().finish()

@plain.route("/open", methods=["POST"])
def reopen():
    Ticket().reopen()
"#;
    let tasks = r#"
from shop.models import Ticket

@shared_task
def close_later():
    Ticket().finish()

def plan():
    return close_later.s()
"#;
    let urls = r#"
from django.urls import include, path
from shop import child_urls as child

urlpatterns = [path("t/", include(child))]
"#;
    let child_urls = r#"
from django.urls import path
from shop.tasks import close_later

def view(request):
    close_later.delay()

urlpatterns = [path("close/", view)]
"#;
    let g = index_sources(
        &[
            ("shop/models.py", models),
            ("shop/notes.py", notes),
            ("shop/api.py", api),
            ("shop/flaskapp.py", flask),
            ("shop/tasks.py", tasks),
            ("shop/urls.py", urls),
            ("shop/child_urls.py", child_urls),
        ],
        &[],
    )
    .unwrap();
    let edge = |kind: &str, from: &str, to: &str| {
        g.edges.iter().any(|e| format!("{:?}", e.kind).eq_ignore_ascii_case(kind) && e.from.ends_with(from) && e.to.ends_with(to))
    };
    let all: Vec<String> = g.edges.iter().map(|e| format!("{:?} {} -> {}", e.kind, e.from, e.to)).collect();
    assert!(g.nodes.iter().any(|n| n.id == "endpoint:http:POST /api/tickets/:id/done"), "nested mounts without a doubled slash: {all:#?}");
    assert!(!edge("calls", "shop/api.py:done", "shop/models.py:Ticket.finish"), "the last binding before the call wins");
    assert!(edge("calls", "shop/api.py:again", "shop/models.py:Ticket.reopen"), "a nested function's binding is its own");
    let named = g.edges.iter().find(|e| e.from.ends_with("shop/api.py:close") && e.to.ends_with("shop/models.py:Ticket.finish")).is_some();
    assert!(!named, "`current_ticket` is not named after `Ticket`; `note` names `Note`, which writes nothing");
    let by_name = g
        .edges
        .iter()
        .find(|e| e.from.ends_with("shop/api.py:finish_it") && e.to.ends_with("shop/models.py:Ticket.finish"))
        .expect("`ticket` names `Ticket`");
    assert_eq!(by_name.provenance.confidence, marco_graph::Confidence::Medium);
    assert!(
        !edge("calls", "shop/api.py:merge", "shop/models.py:Ticket.finish"),
        "a dict literal and another object's attribute are not named after a class"
    );
    assert!(edge("calls", "shop/api.py:Payload.update", "shop/models.py:Ticket.finish"), "`self.ticket` is");
    assert!(g.nodes.iter().any(|n| n.id == "endpoint:http:POST /custom/close"), "a Flask mount prefix replaces the blueprint's: {all:#?}");
    assert!(g.nodes.iter().any(|n| n.id == "endpoint:http:POST /plain/open"), "a Flask mount without a prefix keeps the blueprint's");
    assert!(!edge("requests", "shop/tasks.py:plan", "endpoint:topic:shop.tasks.close_later"), "a signature is not a dispatch");
    assert!(edge("requests", "shop/child_urls.py:view", "endpoint:topic:shop.tasks.close_later"), "include() of an imported module alias: {all:#?}");
    assert!(g.nodes.iter().any(|n| n.id == "endpoint:http:* /t/close"));
}

#[test]
fn python_holders_have_a_data_shape() {
    let models = r#"
from enum import Enum
from typing import Literal, Optional
from django.db import models
from sqlalchemy import Column, Integer, String, ForeignKey
from sqlalchemy.orm import Mapped, mapped_column, relationship

class Status(str, Enum):
    NEW = "new"
    PAID = "paid"

class Stamped(models.Model):
    created_at = models.DateTimeField(auto_now_add=True)

    class Meta:
        abstract = True

class Customer(models.Model):
    name = models.CharField(max_length=80)

class Order(Stamped):
    STATUS_NEW = "new"
    objects = models.Manager()
    status = models.CharField(max_length=10, choices=[("new", "New"), ("paid", "Paid")], default="new")
    total = models.DecimalField(max_digits=9, decimal_places=2)
    paid = models.BooleanField(default=False)
    customer = models.ForeignKey(Customer, on_delete=models.CASCADE, null=True)
    tags = models.ManyToManyField("Tag")
    extra = models.JSONField(default=dict)

    def pay(self):
        self.status = "paid"
        self.save()

class Line:
    pass

class Invoice(Base):
    __tablename__ = "invoices"
    id = Column(Integer, primary_key=True)
    state: Mapped[Status] = mapped_column(default=Status.NEW)
    note: Mapped[Optional[str]] = mapped_column(String(200))
    number = Column("invoice_no", String(20), nullable=True)
    lines = relationship("Line", uselist=True)

    def pay(self):
        self.state = Status.PAID

class Job(Base):
    status = Column(String(20), server_default="queued")

    def run(self):
        self.status = "running"

    def finish(self):
        self.status = "done"

class Payment(BaseModel):
    status: Status
    kind: Literal["card", "cash"]
    amounts: list[float]
    memo: str | None = None
    value: Optional[str] | list[int]
    code: Literal["a,b", "c]"]
    either: Union[Optional[str], int]
    cache: typing.ClassVar[dict] = {}
    other: "ClassVar[int]" = 0

class A(BaseModel):
    pick: str

class B(BaseModel):
    pick: int

class Both(A, B):
    status: Status
"#;
    let g = index_sources(&[("shop/models.py", models)], &[]).unwrap();
    let shape = |owner: &str| {
        g.state_machines.iter().flat_map(|m| &m.shapes).find(|s| s.owner == owner).unwrap_or_else(|| panic!("a shape for {owner}")).clone()
    };
    let order = shape("Order");
    let props = order.schema["properties"].as_object().unwrap();
    let keys: Vec<&str> = props.keys().map(String::as_str).collect();
    for k in ["created_at", "status", "total", "paid", "customer", "tags", "extra"] {
        assert!(keys.contains(&k), "{k} in {keys:?}");
    }
    assert!(
        !keys.contains(&"STATUS_NEW") && !keys.contains(&"objects") && !keys.contains(&"pay"),
        "constants, managers and methods are not data: {keys:?}"
    );
    assert_eq!(props["status"]["enum"], serde_json::json!(["new", "paid"]), "a string column holding a state");
    assert_eq!(props["total"]["type"], "number");
    assert_eq!(props["paid"]["type"], "boolean");
    assert_eq!(props["created_at"]["type"], "string", "a base model's fields");
    assert_eq!(props["customer"]["properties"]["name"]["type"], "string", "a foreign key expands");
    assert_eq!(props["tags"]["type"], "array");
    assert_eq!(order.optional_fields, vec!["customer"], "null=True");

    let invoice = shape("Invoice");
    let props = invoice.schema["properties"].as_object().unwrap();
    assert_eq!(props["state"]["enum"], serde_json::json!(["NEW", "PAID"]), "Mapped[Enum]");
    assert_eq!(props["id"]["type"], "number");
    assert_eq!(props["number"]["type"], "string", "a named Column");
    assert_eq!(props["lines"]["type"], "array");
    let mut optional = invoice.optional_fields.clone();
    optional.sort();
    assert_eq!(optional, vec!["note", "number"]);

    let payment = shape("Payment");
    let props = payment.schema["properties"].as_object().unwrap();
    assert_eq!(props["kind"]["enum"], serde_json::json!(["card", "cash"]), "Literal");
    assert_eq!(props["amounts"]["items"]["type"], "number");
    let mut optional = payment.optional_fields.clone();
    optional.sort();
    assert_eq!(optional, vec!["either", "memo", "value"], "nullable union branches");
    assert_eq!(props["value"]["oneOf"][1]["type"], "array", "mixed union syntax keeps every branch: {}", props["value"]);
    assert_eq!(props["code"]["enum"], serde_json::json!(["a,b", "c]"]), "Literal strings with punctuation");
    assert!(props.get("cache").is_none() && props.get("other").is_none(), "qualified and quoted ClassVar");
    let both = shape("Both");
    assert_eq!(both.schema["properties"]["pick"]["type"], "string", "the first base wins");

    let job = g.state_machines.iter().find(|m| m.name == "Job.status").expect("Job.status");
    assert!(job.states.iter().any(|s| s.value == "queued" && s.initial), "server_default: {:?}", job.states);
}

#[test]
fn a_python_client_reaches_the_service_its_host_names() {
    // The compose host `product_service` is the product service; the catalog
    // service declares the same route, so only the host tells them apart.
    let compose = r#"
services:
  order_app:
    build: ./services/order
  product_app:
    build:
      context: ./services/product
    container_name: product_service
  catalog:
    build: ./services/catalog
  db:
    image: postgres:15
"#;
    let constants = r#"PRODUCT_SERVICE_URL = "http://product_service:8008""#;
    let client = r#"
import requests

from core.constants import PRODUCT_SERVICE_URL


def validate_product_stock(order: dict):
    url = f"{PRODUCT_SERVICE_URL}/api/products/{order['product_id']}"
    return requests.get(url, headers={})
"#;
    let server = r#"
const express = require('express');
const productRoutes = require('./routes/product.route.js');
const app = express();
app.use("/api/products", productRoutes);
const cache = new Map();
cache.get("/api/products/cached", fallback);
"#;
    let routes = r#"
const express = require('express');
const productController = require('../controllers/product.controller');
const router = express.Router();
router.get('/:id', productController.getProductById);
module.exports = router;
"#;
    let catalog = r#"
import express from "express";
const app = express();
app.get("/api/products/:id", async (req, res) => res.json({}));
"#;
    let g = index_sources(
        &[
            ("docker-compose.yml", compose),
            ("services/order/core/constants.py", constants),
            ("services/order/order/services.py", client),
            ("services/product/server.js", server),
            ("services/product/routes/product.route.js", routes),
            ("services/catalog/index.ts", catalog),
        ],
        &["express"],
    )
    .unwrap();
    let request =
        g.edges.iter().find(|e| e.kind == marco_graph::EdgeKind::Requests && e.from.ends_with("services.py:validate_product_stock")).unwrap();
    assert_eq!(request.to, "endpoint:http:product_app:GET /api/products/:id", "{request:?}");
    assert_eq!(request.attrs["service"], json!("service:product_app"));
    // Both services declare the route: one endpoint each, in its own service.
    let contains = edges(&g, marco_graph::EdgeKind::Contains);
    assert!(contains.contains(&("service:product_app", "endpoint:http:product_app:GET /api/products/:id")), "{contains:?}");
    assert!(contains.contains(&("service:catalog", "endpoint:http:catalog:GET /api/products/:id")));
    // A route whose CommonJS handler cannot be followed is still a route; a `Map` is not a router.
    assert!(!g.nodes.iter().any(|n| n.id.contains("/api/products/cached")));
    let services: Vec<(&str, &serde_json::Value)> =
        g.nodes.iter().filter(|n| n.kind == marco_graph::NodeKind::Service).map(|n| (n.name.as_str(), &n.attrs["source"])).collect();
    assert_eq!(services.len(), 4, "{services:?}");
}

#[test]
fn client_urls_resolve_through_environment_and_settings() {
    let compose = r#"
services:
  orders:
    build: ./orders
    environment:
      - PAYMENTS_URL=http://payments:8000
      - APP_INVENTORY_URL=http://inventory:8000
  payments:
    build: ./payments
  inventory:
    build: ./inventory
"#;
    let settings = r#"
from pydantic_settings import BaseSettings, SettingsConfigDict


class Settings(BaseSettings):
    model_config = SettingsConfigDict(env_prefix="APP_")
    inventory_url: str = "http://localhost:9000"


settings = Settings()
"#;
    let clients = r#"
import os
import httpx
from app.settings import settings

PAYMENTS = os.getenv("PAYMENTS_URL", "http://localhost:8001")


async def charge(order_id: str):
    async with httpx.AsyncClient(base_url=PAYMENTS) as client:
        return await client.post(f"/charges/{order_id}")


def reserve(sku):
    return httpx.put(settings.inventory_url + "/stock/" + sku)


class Shipping:
    def __init__(self):
        self.http = httpx.Client(base_url=os.environ["SHIPPING_URL"])

    def ship(self, order_id):
        return self.http.post("/shipments", json={"order": order_id})
"#;
    let payments = r#"
from fastapi import FastAPI
app = FastAPI()

@app.post("/charges/{order_id}")
async def create_charge(order_id: str):
    return {}

@app.put("/stock/{sku}")
async def not_the_inventory(sku: str):
    return {}
"#;
    let inventory = r#"
from fastapi import FastAPI
app = FastAPI()

@app.put("/stock/{sku}")
async def reserve_stock(sku: str):
    return {}
"#;
    let g = index_sources(
        &[
            ("docker-compose.yml", compose),
            ("orders/app/settings.py", settings),
            ("orders/app/clients.py", clients),
            ("payments/main.py", payments),
            ("inventory/main.py", inventory),
        ],
        &[],
    )
    .unwrap();
    let to = |from: &str| {
        g.edges
            .iter()
            .find(|e| e.kind == marco_graph::EdgeKind::Requests && e.from == format!("fn:orders/app/clients.py:{from}"))
            .unwrap_or_else(|| panic!("no request from {from}: {:#?}", edges(&g, marco_graph::EdgeKind::Requests)))
    };
    let charge = to("charge");
    assert_eq!(charge.to, "endpoint:http:POST /charges/:order_id");
    assert_eq!(charge.attrs["resolvedUrl"], json!("http://payments:8000/charges/{order_id}"));
    assert_eq!(charge.attrs["config"][0]["variable"], json!("PAYMENTS_URL"));
    assert_eq!(charge.attrs["config"][0]["file"], json!("docker-compose.yml"));
    assert!(charge.provenance.reason.as_deref().unwrap().contains("PAYMENTS_URL is http://payments:8000 in docker-compose.yml:6"), "{charge:?}");
    // A pydantic settings field reads `APP_` + its name; both services declare
    // `PUT /stock/{sku}`, and the configured host picks the inventory one.
    let reserve = to("reserve");
    assert_eq!(reserve.to, "endpoint:http:inventory:PUT /stock/:sku", "{reserve:?}");
    assert_eq!(reserve.attrs["config"][0]["variable"], json!("APP_INVENTORY_URL"));
    // Not set anywhere: the call keeps its placeholder and matches nothing.
    let ship = to("Shipping.ship");
    assert_eq!(ship.to, "endpoint:http:POST {env:SHIPPING_URL}/shipments");
    assert!(!ship.attrs.contains_key("service"));
}

#[test]
fn a_frontend_reaches_its_backend_through_a_published_port() {
    let compose = r#"
services:
  api:
    build: ./api
    ports:
      - "8001:8000"
  admin:
    build: ./admin
    ports: ["8002:8000"]
"#;
    let api = r#"
import express from "express";
const app = express();
app.get("/health", (req, res) => res.send("ok"));
app.get("/books", (req, res) => res.json([]));
"#;
    let admin = r#"
import express from "express";
const app = express();
app.get("/health", (req, res) => res.send("ok"));
"#;
    let web = r#"
const API = import.meta.env.VITE_API_URL ?? "http://localhost:3000";
export const health = () => fetch(`${API}/health`);
export const books = () => fetch(API + "/books");
"#;
    let g = index_sources(
        &[
            ("docker-compose.yml", compose),
            ("api/server.ts", api),
            ("admin/server.ts", admin),
            ("web/package.json", "{}"),
            ("web/.env.example", "VITE_API_URL=http://localhost:8001\n"),
            ("web/src/api.ts", web),
        ],
        &["express"],
    )
    .unwrap();
    let requests = edges(&g, marco_graph::EdgeKind::Requests);
    assert!(requests.contains(&("fn:web/src/api.ts:health", "endpoint:http:api:GET /health")), "{requests:#?}");
    // Each service keeps its own `GET /health`, served by its own handler.
    let serves = edges(&g, marco_graph::EdgeKind::Serves);
    assert!(serves.contains(&("endpoint:http:admin:GET /health", "fn:admin/server.ts:GET /health")), "{serves:#?}");
    assert!(requests.contains(&("fn:web/src/api.ts:books", "endpoint:http:GET /books")));
    let health = g.edges.iter().find(|e| e.from == "fn:web/src/api.ts:health").unwrap();
    assert_eq!(health.attrs["service"], json!("service:api"));
    assert!(health.provenance.reason.as_deref().unwrap().contains("the port is the one api publishes"), "{health:?}");
    // Matched by a localhost port, not a host name: likely, not certain.
    assert_eq!(health.provenance.confidence, Confidence::Medium);
    let web = g.nodes.iter().find(|n| n.id == "service:web").unwrap();
    assert_eq!(web.attrs["source"], json!("package"));
}

#[test]
fn a_script_with_a_runtime_base_reaches_a_django_route() {
    let js = r#"
function submitForm() {
    var base = document.getElementById("base-url").getAttribute("href").slice(0, -1);
    return fetch(base + "/accounts/signup/", {method: "POST", body: payload});
}
"#;
    let views = r#"
from shop.models import Account

def signup(request):
    account = Account()
    account.open()
"#;
    let models = r#"
class Account:
    status: str

    def open(self):
        self.status = "open"

    def close(self):
        self.status = "closed"
"#;
    let urls = r#"
from django.urls import path
from shop import views

urlpatterns = [path("accounts/signup/", views.signup)]
"#;
    let g = index_sources(&[("static/js/signup.js", js), ("shop/views.py", views), ("shop/models.py", models), ("shop/urls.py", urls)], &[]).unwrap();
    let all: Vec<String> = g.edges.iter().map(|e| format!("{:?} {} -> {}", e.kind, e.from, e.to)).collect();
    assert!(g.edges.iter().any(|e| e.from.ends_with("signup.js:submitForm") && e.to == "endpoint:http:* /accounts/signup"), "{all:#?}");
}

#[test]
fn raw_sql_in_typescript_templates_is_a_machine() {
    let code = r#"
export const STATES = Object.freeze({ created: 'created', active: 'active', done: 'done' })

function createType (schema: string) {
  return `CREATE TYPE ${schema}.job_state AS ENUM ('${STATES.created}', '${STATES.active}', '${STATES.done}')`
}

function createTable (schema: string) {
  return `CREATE TABLE ${schema}.job (id uuid, state ${schema}.job_state not null default '${STATES.created}')`
}

export function fetchNext (schema: string, table: string, fenced: boolean) {
  const where = ['name = $1', `state < '${STATES.active}'`].filter(Boolean).join('\n AND ')
  return `
    WITH next AS (SELECT id FROM ${schema}.${table} WHERE ${where} FOR UPDATE SKIP LOCKED)
    UPDATE ${schema}.${table} j SET state = '${STATES.active}'
    FROM next WHERE j.id = next.id ${fenced ? "AND j.state = 'active'" : ''}
  `
}

export function finish (schema: string) {
  return `UPDATE ${schema}.job SET state = '${STATES.done}' WHERE id = $1 AND state = '${STATES.active}'`
}
"#;
    let g = index_sources(&[("plans.ts", code)], &[]).unwrap();
    let m = machine(&g, "job.state");
    assert_eq!(values(m), vec!["created", "active", "done"]);
    assert_eq!(initial(m), vec!["created"]);
    let fetch = updates(m).into_iter().find(|t| t.trigger == "fetchNext").expect("fetchNext");
    assert_eq!(fetch.from, vec!["created"], "the CTE picks rows below active (enum order), joined by id");
    assert_eq!(fetch.to, vec!["active"]);
    let finish = updates(m).into_iter().find(|t| t.trigger == "finish").expect("finish");
    assert_eq!((finish.from.clone(), finish.to.clone()), (vec!["active".to_string()], vec!["done".to_string()]));
    assert_eq!(finish.write.line, 22);
}

#[test]
fn raw_sql_in_python_and_sql_files() {
    let py = r#"
def statement(*ctes: str) -> str:
    return "WITH\n" + ",\n".join(c for c in ctes if c) + "\nSELECT * FROM claimed"

class Queries:
    def enqueue(self) -> str:
        return f"INSERT INTO {self.names.queue_table} (id, status) SELECT id, 'queued' FROM input"

    def requeue(self) -> str:
        queue = self.names.queue_table
        return f"UPDATE {queue} SET status = 'queued' WHERE id = ANY($1) AND status = 'failed'"

def dequeue(names) -> str:
    queue = names.queue_table
    return statement(
        f"picked AS (SELECT id FROM {queue} WHERE status = 'queued' FOR UPDATE SKIP LOCKED)",
        f"claimed AS (UPDATE {queue} SET status = 'picked' WHERE id IN (SELECT id FROM picked) RETURNING *)",
    )

def fail(names) -> str:
    return "UPDATE {} SET status = 'failed' WHERE id = $1".format(names.queue_table)
"#;
    let sql = "CREATE TABLE orders (id int, stage text CHECK (stage IN ('new', 'paid', 'shipped')) DEFAULT 'new');\n\
               CREATE FUNCTION ship(o int) RETURNS void AS $$\n\
               BEGIN\n  UPDATE orders SET stage = 'shipped' WHERE id = o AND stage = 'paid';\nEND;\n$$ LANGUAGE plpgsql;\n";
    let g = index_sources(&[("queue/queries.py", py), ("db/schema.sql", sql), ("tests/test_queue.py", "x = \"UPDATE q SET status = 'gone'\"")], &[])
        .unwrap();
    let m = machine(&g, "queue_table.status");
    let pair = |trigger: &str| {
        let t = m.transitions.iter().find(|t| t.trigger == trigger).unwrap_or_else(|| panic!("{trigger}"));
        (t.from.clone(), t.to.clone())
    };
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(pair("enqueue"), (v(&[]), v(&["queued"])));
    assert_eq!(pair("requeue"), (v(&["failed"]), v(&["queued"])), "a local alias of the table");
    assert_eq!(pair("dequeue"), (v(&["queued"]), v(&["picked"])), "CTEs passed side by side to a *args helper");
    assert_eq!(pair("fail"), (v(&["*"]), v(&["failed"])), "str.format fills the table");
    assert!(!values(m).contains(&"gone"), "SQL in tests is not the app");
    let orders = machine(&g, "orders.stage");
    assert_eq!(values(orders), vec!["new", "paid", "shipped"]);
    assert_eq!(initial(orders), vec!["new"]);
    let ship = &updates(orders)[0];
    assert_eq!((ship.trigger.as_str(), ship.from.clone(), ship.to.clone()), ("ship", v(&["paid"]), v(&["shipped"])));
}

#[test]
fn recordset_fields_pass_only_through_subqueries_that_select_them() {
    let schema =
        "CREATE TYPE job_state AS ENUM ('created', 'active', 'completed');\nCREATE TABLE job (id int, state job_state NOT NULL DEFAULT 'created');\n";
    let plans = r#"
export function copyJobs() {
  return `INSERT INTO job (state) SELECT j.state FROM (SELECT 'active' AS state FROM json_to_recordset($1::json) AS x (state text)) j`
}
export function finish() { return "UPDATE job SET state = 'completed' WHERE state = 'active'" }
"#;
    let caller = r#"
import * as plans from './plans'
export function run() {
  const jobs = [{ state: 'completed' }]
  return { text: plans.copyJobs(), values: [JSON.stringify(jobs)] }
}
"#;
    let g = index_sources(&[("migrations/1.sql", schema), ("src/plans.ts", plans), ("src/caller.ts", caller)], &[]).unwrap();
    let m = machine(&g, "job.state");
    let insert = m.transitions.iter().find(|t| t.trigger == "copyJobs").expect("the insert");
    assert!(!insert.to.contains(&"completed".to_string()), "`j.state` is the subquery's literal, not the recordset's: {:?}", insert.to);
}

#[test]
fn tables_declared_in_code_give_defaults_and_keep_placeholders_apart() {
    let schema = r#"
from app.schema.model import Table, column

def queue_table(settings):
    return Table(name=TableName(settings.queue_table), columns=(column("id", "bigint"), column("status", settings.status_type, not_null=True)))

def schedules_table(settings):
    status = settings.status_type
    return Table(name=TableName(settings.schedules_table), columns=(column("status", status, default=f"'queued'::{status}"),))
"#;
    let queries = r#"
def requeue(s) -> str:
    return f"UPDATE {s.queue_table} SET status = 'queued' WHERE status = 'failed'"

def fail(s) -> str:
    return f"UPDATE {s.queue_table} SET status = 'failed' WHERE status = 'picked'"

def pick(s) -> str:
    return f"UPDATE {s.schedules_table} SET status = 'picked' WHERE status = 'queued'"

def reset(s) -> str:
    return f"UPDATE {s.schedules_table} SET status = 'queued' WHERE status = 'picked'"
"#;
    // A table that is not a schema: a terminal UI's, with a column default.
    let ui = "from rich.table import Table\n\ndef show():\n    return Table(\"queue_table\", columns=(column(\"status\", default=\"hidden\"),))\n";
    let g = index_sources(&[("app/schema.py", schema), ("app/queries.py", queries), ("app/ui.py", ui)], &[]).unwrap();
    let schedules = machine(&g, "schedules_table.status");
    assert_eq!(initial(schedules), vec!["queued"], "the f-string default's quoted word");
    assert!(schedules.transitions.iter().all(|t| ["pick", "reset"].contains(&t.trigger.as_str())), "{:?}", schedules.transitions);
    let queue = machine(&g, "queue_table.status");
    assert!(initial(queue).is_empty(), "a column without a default gives no initial state, and a UI table is not a schema");
    assert!(queue.transitions.iter().any(|t| t.trigger == "fail"), "both tables declare status, so neither takes the other's writes");
}

#[test]
fn sql_parameters_take_the_values_their_runs_pass() {
    let plans = r#"
export function insertRetryJob (schema: string, table: string): string {
  return `INSERT INTO ${schema}.job (id, state) VALUES ($1, $2) ON CONFLICT DO NOTHING`
}
export function moveJob (schema: string): string {
  return `UPDATE ${schema}.job SET state = $3 WHERE id = $1 AND state = $2`
}
"#;
    let manager = r#"
import * as plans from './plans'
import { STATES } from './states'
export class Manager {
  async fail (job, canRetry) {
    const insertSql = plans.insertRetryJob(this.schema, table)
    if (canRetry) {
      await tx.executeSql(insertSql, [job.id, 'retry'])
    } else {
      await tx.executeSql(insertSql, [job.id, STATES.failed])
    }
  }
  async start (id) { return this.move(id, STATES.created, 'active') }
  async finish (id) { return this.move(id, 'active', STATES.done) }
  async move (id, from, to) {
    return this.db.query(plans.moveJob(this.schema), [id, from, to])
  }
}
"#;
    let states = "export const STATES = { created: 'created', failed: 'failed', done: 'done' }";
    let g = index_sources(&[("src/plans.ts", plans), ("src/manager.ts", manager), ("src/states.ts", states)], &[]).unwrap();
    let m = machine(&g, "job.state");
    let t = |trigger: &str| m.transitions.iter().find(|t| t.trigger == trigger).map(|t| (t.from.clone(), t.to.clone()));
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(t("insertRetryJob"), Some((v(&[]), v(&["failed", "retry"]))), "{:#?}", m.transitions);
    assert_eq!(t("moveJob"), Some((v(&["active", "created"]), v(&["active", "done"]))), "a caller's arguments, through a parameter");
}

#[test]
fn sql_parameters_follow_prepared_statements_and_stop_where_unknown() {
    let jobs = r#"
export function finish(db) { db.prepare("UPDATE jobs SET status = ? WHERE id = ?").run('done', 1) }
export function start(db) {
  const stmt = db.prepare("UPDATE jobs SET status = ? WHERE id = ? AND status = 'ready'")
  stmt.run('active', 2)
}
export function fail(db, prefix) {
  const to = 'failed'
  db.run("UPDATE jobs SET status = ? WHERE status = 'active'", ...prefix, to)
}
export function ship(db) {
  let sql = "UPDATE jobs SET status = $1 WHERE status = 'done'"
  sql = "UPDATE orders SET status = $1 WHERE status = 'paid'"
  db.query(sql, ['shipped'])
}
export function archive(db, from) { db.query("UPDATE jobs SET status = 'archived' WHERE status <> $1", [from]) }
export function archiveReady(db) { archive(db, 'ready') }
export function archiveActive(db) { archive(db, 'active') }
"#;
    let g = index_sources(&[("src/jobs.ts", jobs)], &[]).unwrap();
    let m = machine(&g, "jobs.status");
    let t = |trigger: &str| m.transitions.iter().find(|t| t.trigger == trigger).map(|t| (t.from.clone(), t.to.clone()));
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(t("finish").map(|t| t.1), Some(v(&["done"])), "prepare(...).run binds: {:#?}", m.transitions);
    assert_eq!(t("start"), Some((v(&["ready"]), v(&["active"]))), "a prepared statement kept in a variable");
    assert!(
        t("fail").is_some_and(|(_, to)| to.contains(&"*".to_string())),
        "a spread leaves later positions unknown: {:?}",
        m.transitions.iter().map(|t| (&t.trigger, &t.from, &t.to)).collect::<Vec<_>>()
    );
    assert!(t("ship").is_none_or(|(_, to)| !to.contains(&"shipped".to_string())), "a reassigned variable no longer runs the jobs update");
    assert!(
        t("archive").is_some_and(|(from, _)| from.contains(&"ready".to_string()) || from == v(&["*"])),
        "<> $1 bound to two values excludes neither"
    );
}

#[test]
fn rust_sqlx_macros_bind_enum_variants() {
    let create = "create type app.job_state as enum ('pending', 'running', 'done', 'failed');\n\
                  create table app.job (id uuid primary key, state app.job_state not null default 'pending');";
    let alter = "alter type app.job_state add value if not exists 'paused' after 'running';";
    let state = r#"
#[derive(sqlx::Type)]
#[sqlx(type_name = "app.job_state", rename_all = "snake_case")]
pub enum State { Pending, Running, Paused, Done, Failed }
"#;
    let queue = r##"
use crate::state::State as JobState;

pub async fn enqueue(db: &Pool) -> Result {
    sqlx::query!(r#"insert into app.job (id) values ($1)"#, id).execute(db).await?;
    Ok(())
}

pub async fn claim(db: &Pool) -> Result {
    sqlx::query!(
        r#"update app.job set state = $2 where id = $1 and state = $3"#,
        id,
        JobState::Running as JobState,
        JobState::Pending as JobState,
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn cancel(db: &Pool) -> Result {
    sqlx::query!("update app.job set state = 'failed' where id = $1 and state < $2", id, JobState::Done as _)
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    async fn reset(db: &Pool) {
        sqlx::query!("update app.job set state = 'done' where id = $1", id).execute(db).await.unwrap();
    }
}
"##;
    let g = index_sources(
        &[("migrations/0_init.sql", create), ("migrations/1_paused.sql", alter), ("src/state.rs", state), ("src/queue.rs", queue)],
        &[],
    )
    .unwrap();
    let m = machine(&g, "job.state");
    let t = |trigger: &str| m.transitions.iter().filter(|t| t.trigger == trigger).map(|t| (t.from.clone(), t.to.clone())).collect::<Vec<_>>();
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(
        m.states.iter().map(|s| s.value.clone()).collect::<Vec<_>>(),
        v(&["pending", "running", "paused", "done", "failed"]),
        "ADD VALUE ... AFTER in a later migration"
    );
    assert_eq!(t("enqueue"), vec![(v(&[]), v(&["pending"]))], "an insert that leaves the state out: {:#?}", m.transitions);
    assert_eq!(t("claim"), vec![(v(&["pending"]), v(&["running"]))], "enum variants through a `use ... as` alias");
    assert_eq!(t("cancel"), vec![(v(&["paused", "pending", "running"]), v(&["failed"]))], "`< $2` bound to a variant, in enum order");
    assert!(t("reset").is_empty(), "test modules are skipped");
}

#[test]
fn rust_flow_from_routes_and_jobs_to_writes() {
    let models = r#"
pub enum OrderState { Draft, Placed, Shipped, Cancelled }
pub struct Order { pub id: u64, pub state: OrderState }
impl Order {
    pub fn place(&mut self) { self.state = OrderState::Placed; }
    pub fn ship(&mut self) { self.state = OrderState::Shipped; }
    pub fn cancel(&mut self) { self.state = OrderState::Cancelled; }
}
pub fn find(id: u64) -> Order { Order { id, state: OrderState::Draft } }
pub fn unrelated() {}
"#;
    let rocket_api = r#"
use rocket::{post, routes, Route};
use crate::models::{find, Order};

pub fn routes() -> Vec<Route> {
    let mut r = routes![place_order];
    r.append(&mut admin::routes());
    r
}

#[post("/orders/<id>/place?<force>")]
fn place_order(id: u64, force: bool) {
    let mut order = find(id);
    order.place();
}
"#;
    let rocket_admin = r#"
use rocket::{post, routes, Route};
pub fn routes() -> Vec<Route> { routes![cancel_order] }

#[post("/orders/<id>/cancel")]
fn cancel_order(id: u64) {
    let mut order: Order = crate::models::find(id);
    order.cancel();
}
"#;
    let rocket_main = r#"
use api::routes as core_routes;
fn launch(base: &str) {
    rocket::build().mount([base, "/api"].concat(), core_routes());
    let mut sched = JobScheduler::new();
    sched.add(Job::new(CONFIG.ship_schedule().parse().unwrap(), || { ship_all(); }));
}
fn ship_all() {
    let mut order = models::find(1);
    order.ship();
}
"#;
    let axum = r#"
use axum::{routing::{get, post}, Router};
pub fn router() -> Router {
    Router::new().nest("/v2", Router::new().route("/orders/:id/ship", post(ship_handler).get(show)))
}
async fn ship_handler() { super::ship_all(); }
async fn show() { crate::models::unrelated(); }
fn app() -> Router { Router::new().nest("/svc", router()) }
"#;
    let actix = r#"
use actix_web::web;
fn config(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/act").service(web::resource("/orders/{id}/place").route(web::post().to(place_it))));
}
async fn place_it() { let mut o = crate::models::find(2); o.place(); }
fn chained(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/ch").service(ship_it).service(place_too));
}
#[post("/ship")]
async fn ship_it() { super::super::ship_all(); }
#[post("/place")]
async fn place_too() { let mut o = crate::models::find(3); o.place(); }
use std::mem::drop as drop;
fn cleanup() { drop(1); }
"#;
    let g = index_sources(
        &[
            ("src/models.rs", models),
            ("src/api/mod.rs", rocket_api),
            ("src/api/admin.rs", rocket_admin),
            ("src/main.rs", rocket_main),
            ("src/web/axum_routes.rs", axum),
            ("src/web/actix_routes.rs", actix),
        ],
        &[],
    )
    .unwrap();
    let edge = |kind: &str, from: &str, to: &str| {
        g.edges.iter().any(|e| format!("{:?}", e.kind).eq_ignore_ascii_case(kind) && e.from.ends_with(from) && e.to.ends_with(to))
    };
    let all: Vec<String> = g.edges.iter().map(|e| format!("{:?} {} -> {}", e.kind, e.from, e.to)).collect();
    assert!(
        edge("serves", "endpoint:http:POST /api/orders/:id/place", "src/api/mod.rs:place_order"),
        "a mount through a re-exported helper, query dropped: {all:#?}"
    );
    assert!(
        edge("serves", "endpoint:http:POST /api/orders/:id/cancel", "src/api/admin.rs:cancel_order"),
        "routes appended from another module's helper"
    );
    assert!(edge("calls", "src/api/mod.rs:place_order", "src/models.rs:Order.place"), "a method on a local's type");
    assert!(edge("calls", "src/api/admin.rs:cancel_order", "src/models.rs:Order.cancel"), "an annotated local");
    assert!(edge("serves", "endpoint:schedule:ship_all", "src/main.rs:ship_all"), "a scheduled job's closure");
    assert!(
        edge("serves", "endpoint:http:POST /svc/v2/orders/:id/ship", "axum_routes.rs:ship_handler"),
        "axum nest around a route and around the router function: {all:#?}"
    );
    assert!(edge("calls", "axum_routes.rs:ship_handler", "src/main.rs:ship_all"));
    assert!(edge("serves", "endpoint:http:POST /act/orders/:id/place", "actix_routes.rs:place_it"), "actix scope and resource");
    assert!(edge("serves", "endpoint:http:POST /ch/ship", "actix_routes.rs:ship_it"), "one scope prefix for chained services: {all:#?}");
    assert!(!all.iter().any(|e| e.contains("/ch/ch")), "a sibling service adds no prefix");
    assert!(edge("serves", "endpoint:http:GET /svc/v2/orders/:id/ship", "axum_routes.rs:show"), "a chained method router");
    assert!(!g.nodes.iter().any(|n| n.id.ends_with("models.rs:unrelated")), "calls that reach no state are dropped");
}

#[test]
fn rust_enums_fields_writes_and_guards() {
    let models = r#"
pub enum OrderState { Draft, Placed, Shipped, Cancelled }
pub enum PayStatus { Pending = 0, Paid = 1, Refunded = 2 }

pub struct Order { pub id: u64, pub state: OrderState }
pub struct Payment { pub id: u64, pub status: i32 }

impl Order {
    pub fn new(id: u64) -> Self { Self { id, state: OrderState::Draft } }
    pub fn place(&mut self) -> Result<()> {
        if self.state != OrderState::Draft {
            bail!("not a draft");
        }
        self.state = OrderState::Placed;
        Ok(())
    }
    pub fn ship(&mut self) {
        match self.state {
            OrderState::Placed => self.state = OrderState::Shipped,
            _ => {}
        }
    }
    pub fn cancel(&mut self) {
        if matches!(self.state, OrderState::Draft | OrderState::Placed) {
            self.state = OrderState::Cancelled;
        }
    }
}

impl Payment {
    pub fn new(id: u64, status: i32) -> Self { Payment { id, status } }
    pub fn move_to(&mut self, from: i32, to: i32, conn: &Conn) {
        diesel::update(payments::table.filter(payments::status.eq(from))).set(payments::status.eq(to)).execute(conn);
        self.status = to;
    }
}
"#;
    let api = r#"
use crate::models::{Order, Payment, PayStatus};

pub async fn open(id: u64) -> Payment {
    let status = PayStatus::Pending as i32;
    Payment::new(id, status)
}

pub async fn refund(payment: &mut Payment, conn: &Conn) {
    let from = PayStatus::Paid as i32;
    payment.move_to(from, PayStatus::Refunded as i32, conn);
}

pub async fn settle(id: u64, conn: &Conn) -> Result<()> {
    let mut payment = Payment::find(id, conn).await?;
    if payment.status != PayStatus::Pending as i32 {
        err!("already settled");
    }
    payment.status = PayStatus::Paid as i32;
    Ok(())
}

pub async fn reopen(id: u64, paid: bool, conn: &Conn) {
    let mut payment = Payment::find(id, conn).await.unwrap();
    let mut next = PayStatus::Pending as i32;
    if paid {
        next = PayStatus::Paid as i32;
    }
    payment.status = next;
}

#[cfg(test)]
mod tests {
    fn reset(p: &mut Payment) { p.status = PayStatus::Pending as i32; }
}
"#;
    let g = index_sources(&[("src/models.rs", models), ("src/api.rs", api)], &[]).unwrap();
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let order = machine(&g, "OrderState");
    let t = |m: &StateMachine, trigger: &str| {
        m.transitions.iter().filter(|t| t.trigger == trigger).map(|t| (t.from.clone(), t.to.clone())).collect::<Vec<_>>()
    };
    assert_eq!(t(order, "new"), vec![(v(&[]), v(&["Draft"]))], "{:#?}", order.transitions);
    assert_eq!(t(order, "place"), vec![(v(&["Draft"]), v(&["Placed"]))], "an early exit with bail!");
    assert_eq!(t(order, "ship"), vec![(v(&["Placed"]), v(&["Shipped"]))], "a match arm");
    assert_eq!(t(order, "cancel"), vec![(v(&["Draft", "Placed"]), v(&["Cancelled"]))], "matches!");
    let pay = machine(&g, "PayStatus");
    assert_eq!(t(pay, "new"), vec![(v(&[]), v(&["Pending"]))], "a creation's value from the caller of Payment::new: {:#?}", pay.transitions);
    assert_eq!(t(pay, "move_to"), vec![(v(&["Paid"]), v(&["Refunded"]))], "a Diesel filter and the caller's arguments");
    assert_eq!(t(pay, "settle"), vec![(v(&["Pending"]), v(&["Paid"]))], "an integer field written with `as i32`, guarded by err!");
    assert_eq!(t(pay, "reopen"), vec![(v(&["*"]), v(&["Pending", "Paid"]))], "a `let mut` assigned again in a branch");
    assert!(t(pay, "reset").is_empty(), "test modules are skipped");
}

#[test]
fn rust_grouped_uses_pick_between_enums_of_one_name() {
    let tasks = "pub enum Status { Enqueued, Succeeded, Failed }\npub struct Task { pub status: Status }\n";
    let network = "pub enum Status { Up, Down }\n";
    let run = r#"
use my_types::tasks::{Status, Task};
use my_types::network::{self, Status as NetStatus};
use my_types::tasks::Status as TaskStatus;

pub fn cancel(task: &mut Task) {
    task.status = TaskStatus::Failed;
}

pub fn register() -> Task {
    Task { status: Status::Enqueued }
}

pub fn finish(task: &mut Task) {
    task.status = Status::Succeeded;
}

pub fn fail(task: &mut Task) {
    task.status = Status::Failed;
}
"#;
    let g =
        index_sources(&[("crates/my-types/src/tasks.rs", tasks), ("crates/my-types/src/network.rs", network), ("crates/sched/src/run.rs", run)], &[])
            .unwrap();
    let m = g.state_machines.iter().find(|m| m.name == "Status" && m.states.iter().any(|s| s.value == "Enqueued")).expect("the task Status");
    let register = m.transitions.iter().find(|t| t.trigger == "register").expect("register");
    assert_eq!(register.to, vec!["Enqueued".to_string()], "`Status` from a `{{..}}` group in another crate's directory");
    assert!(m.transitions.iter().any(|t| t.trigger == "finish" && t.to == vec!["Succeeded".to_string()]));
    assert!(m.transitions.iter().any(|t| t.trigger == "cancel" && t.to == vec!["Failed".to_string()]), "an aliased import");
}

#[test]
fn rust_offsets_move_an_integer_state_across_its_discriminants() {
    let src = r#"
pub enum MemberStatus {
    Revoked = -1,
    Invited = 0,
    Accepted = 1,
    Confirmed = 2,
}

const DIFF: i32 = 128;

pub struct Member {
    pub status: i32,
}

impl Member {
    pub fn new() -> Self {
        Self { status: MemberStatus::Invited as i32 }
    }

    pub fn accept(&mut self) {
        if self.status == MemberStatus::Invited as i32 {
            self.status = MemberStatus::Accepted as i32;
        }
    }

    pub fn revoke(&mut self) -> bool {
        if self.status > MemberStatus::Revoked as i32 {
            self.status -= DIFF;
            return true;
        }
        false
    }

    pub fn restore(&mut self) -> bool {
        if MemberStatus::Invited as i32 > self.status {
            self.status += DIFF;
            return true;
        }
        false
    }

    pub fn bump(&mut self) {
        self.status += 1;
    }

    pub fn odd(&mut self) {
        if self.status > MemberStatus::Revoked as u8 {
            self.status = MemberStatus::Confirmed as i32;
        }
    }
}

pub enum Phase {
    A,
    B,
    C,
}

pub struct Step {
    pub phase: i32,
}

impl Step {
    pub fn new() -> Self {
        Self { phase: Phase::A as i32 }
    }

    pub fn advance(&mut self) {
        if self.phase < Phase::C as i32 {
            self.phase += 0x1;
        }
    }
}
"#;
    let g = index_sources(&[("src/member.rs", src)], &[]).unwrap();
    let m = machine(&g, "MemberStatus");
    let pair = |trigger: &str| {
        let t = m.transitions.iter().find(|t| t.trigger == trigger).unwrap_or_else(|| panic!("{trigger}"));
        (t.from.clone(), t.to.clone())
    };
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(pair("revoke"), (v(&["Invited", "Accepted", "Confirmed"]), v(&["Revoked"])), "`>` by discriminant, then down past all of them");
    assert_eq!(pair("restore"), (v(&["Revoked"]), v(&["Invited", "Accepted", "Confirmed"])), "the variant on the left");
    assert_eq!(pair("bump"), (v(&["*"]), v(&["*"])), "an offset from an unknown state lands anywhere");
    assert_eq!(pair("odd"), (v(&["*"]), v(&["Confirmed"])), "`as u8` makes -1 the largest, so the order is unknown");
    let phase = machine(&g, "Phase");
    let advance = phase.transitions.iter().find(|t| t.trigger == "advance").expect("advance");
    assert_eq!((advance.from.clone(), advance.to.clone()), (v(&["A", "B"]), v(&["B", "C"])), "a step within the span moves each state");
}

#[test]
fn rust_priors_respect_scope_order_and_alternatives() {
    let src = r#"
pub enum State { A, B, C }
pub struct Job { pub id: u64, pub state: State, pub code: i32 }
pub mod other { pub enum State { A, B, C } }

impl Job {
    pub fn shadowed(&mut self) {
        let next = State::A;
        {
            let next = State::B;
        }
        self.state = next;
    }
    pub fn either(&mut self, flag: bool) {
        let next = if flag { State::A } else { State::B };
        if self.state != next {
            self.state = State::C;
        }
    }
    pub fn twice(&mut self) {
        if self.state != State::A {
            return;
        }
        self.state = State::B;
        self.state = State::C;
    }
    pub fn rebound(&mut self, obj: &mut Job) {
        if obj.state == State::A {
            let mut obj = Job { id: 1, state: State::B, code: 0 };
            obj.state = State::C;
        }
    }
    pub fn unrelated(&mut self, conn: &Conn) {
        self.state = State::B;
        let rows = jobs::table.filter(jobs::state.eq(State::A)).load(conn);
    }
    pub fn qualified(&mut self) {
        self.state = crate::State::C;
    }
    pub fn chain(&mut self) {
        let mut s = State::A;
        s = s; s = s; s = s; s = s; s = s; s = s; s = s; s = s; s = s; s = s;
        s = s; s = s; s = s; s = s; s = s; s = s; s = s; s = s; s = s; s = s;
        s = s; s = s; s = s; s = s; s = s; s = s; s = s; s = s; s = s; s = s;
        self.state = s;
    }
}
"#;
    let g = index_sources(&[("src/lib.rs", src)], &[]).unwrap();
    let m = machine(&g, "State");
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let t = |trigger: &str| m.transitions.iter().filter(|t| t.trigger == trigger).map(|t| (t.from.clone(), t.to.clone())).collect::<Vec<_>>();
    assert_eq!(t("shadowed"), vec![(v(&["*"]), v(&["A"]))], "a `let` in a closed block does not bind: {:#?}", m.transitions);
    assert_eq!(t("either"), vec![(v(&["*"]), v(&["C"]))], "`!=` one of two values excludes neither");
    assert_eq!(t("twice"), vec![(v(&["A"]), v(&["B"])), (v(&["*"]), v(&["C"]))], "a guard ends at the next write");
    assert_eq!(t("rebound"), vec![(v(&[]), v(&["B"])), (v(&["*"]), v(&["C"]))], "a guard on a receiver bound anew says nothing");
    assert_eq!(t("unrelated"), vec![(v(&["*"]), v(&["B"]))], "a later select filter is not a prior");
    assert_eq!(t("qualified"), vec![(v(&["*"]), v(&["C"]))], "a path names its enum among two of one name");
    assert_eq!(t("chain"), vec![(v(&["*"]), v(&["A"]))], "a long chain of reassignments stays bounded");
}

#[test]
fn wrappers_pass_names_and_urls_through_to_their_callers() {
    let api = r#"
export const invoke = <T>(command: string, args?: Record<string, unknown>): Promise<T> =>
  window.__TAURI__.core.invoke(command, args);
export const send = (channel: string) => window.ipcRenderer.invoke(channel);
export function get(path: string) { return fetch(`/api${path}`); }
export function post(this: void, path: string, extra?: string) { return fetch("/v1" + path, { method: "POST" }); }
export function both(p: string) { fetch("/a" + p); fetch("/b" + p); }
export function fixed(path: string) { { const path = "/fixed"; fetch(path); } }
"#;
    let app = r#"
import { invoke, send, get, post, both, fixed } from "./api";
export function App() {
  async function load(command: string) {
    const g = await invoke<Graph>(command);
  }
  async function open() { await load("open_workspace"); }
  async function refresh() { const r = await invoke<Refs>("refs"); }
  async function ping() { await send("ping"); }
  async function books() { await get("/books"); await post("/orders", "/wrong"); }
  function twice() { both("/x"); fixed("/other"); }
}
"#;
    let main = r#"
ipcMain.handle("ping", () => pong());
function pong() {}
"#;
    let commands = r#"
#[tauri::command]
fn open_workspace() {}
#[tauri::command]
fn refs() {}
"#;
    let g = index_sources(&[("ui/api.ts", api), ("ui/App.tsx", app), ("electron/main.ts", main), ("src/main.rs", commands)], &[]).unwrap();
    let requests: Vec<(String, String)> =
        g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).map(|e| (e.from.clone(), e.to.clone())).collect();
    let has = |from: &str, to: &str| requests.iter().any(|(f, t)| f.ends_with(from) && t == to);
    assert!(has("App > open", "endpoint:tauri:open_workspace"), "a name through two wrappers: {requests:#?}");
    assert!(has("App > refresh", "endpoint:tauri:refs"), "`await f<T>(x)` is a call of f");
    assert!(has("App > ping", "endpoint:ipc:main:ping"), "an IPC channel through a wrapper");
    assert!(has("App > books", "endpoint:http:GET /api/books"), "a template URL through a wrapper");
    assert!(has("App > books", "endpoint:http:POST /v1/orders"), "a concatenated URL through a wrapper");
    assert!(!requests.iter().any(|(_, t)| t.contains("{?}") || t.contains("{path}")), "no placeholder routes once callers are known");
    assert!(has("App > twice", "endpoint:http:GET /a/x") && has("App > twice", "endpoint:http:GET /b/x"), "one caller of two requests keeps both");
    assert!(has("api.ts:fixed", "endpoint:http:GET /fixed") && !requests.iter().any(|(_, t)| t.ends_with("/other")), "a local shadows the parameter");
    assert!(!requests.iter().any(|(_, t)| t.contains("wrong")), "an erased `this` parameter takes no argument");
}

#[test]
fn reclassified_kinds_are_not_lifecycles() {
    let code = r#"
pub enum NodeKind { Function, Endpoint, Ui }
pub enum Phase { Open, Review, Closed }
pub enum Color { Red, Green, Blue }
pub struct Node { pub kind: NodeKind }
pub struct Doc { pub phase: Phase }
pub struct Paint { pub color: Color }
impl Node {
    pub fn new() -> Self { Self { kind: NodeKind::Function } }
    pub fn mark(&mut self) { self.kind = NodeKind::Ui; self.kind = NodeKind::Endpoint; }
}
impl Doc {
    pub fn new() -> Self { Self { phase: Phase::Open } }
    pub fn close(&mut self) { if self.phase == Phase::Review { self.phase = Phase::Closed; } }
}
impl Paint {
    pub fn new() -> Self { Self { color: Color::Red } }
    pub fn tint(&mut self) { self.color = Color::Green; }
}
"#;
    let g = index_sources(&[("src/model.rs", code)], &[]).unwrap();
    let lifecycle = |name: &str| g.state_machines.iter().find(|m| m.name == name).map(|m| m.lifecycle);
    assert_eq!(lifecycle("NodeKind"), Some(false), "a kind stays a value kind however often it is reset");
    assert_eq!(lifecycle("Phase"), Some(true), "one update guarded by a prior state is a step");
    assert_eq!(lifecycle("Color"), Some(false), "a single unguarded overwrite is not a lifecycle");
}

#[test]
fn methods_of_one_name_in_one_file_are_separate_functions() {
    let code = r#"
pub enum OrderState { Open, Closed }
pub enum TicketState { Open, Closed }
pub struct Order { pub state: OrderState }
pub struct Ticket { pub state: TicketState }
impl Order {
    pub fn close(&mut self) { if self.state == OrderState::Open { self.state = OrderState::Closed; } }
}
impl Ticket {
    pub fn close(&mut self) { if self.state == TicketState::Open { self.state = TicketState::Closed; } }
}
pub fn close_order(o: &mut Order) { o.close(); }
"#;
    let g = index_sources(&[("src/model.rs", code)], &[]).unwrap();
    let writes = |f: &str, d: &str| g.edges.iter().any(|e| e.kind == marco_graph::EdgeKind::Writes && e.from == f && e.to.ends_with(d));
    assert!(writes("fn:src/model.rs:Order.close", "OrderState"));
    assert!(writes("fn:src/model.rs:Ticket.close", "TicketState"));
    assert!(!writes("fn:src/model.rs:Order.close", "TicketState"), "one method does not take the other's writes");
    let order = g.state_machines.iter().find(|m| m.name == "OrderState").unwrap();
    assert!(order.transitions.iter().all(|t| t.trigger == "close" && t.function == "fn:src/model.rs:Order.close"), "the trigger stays the bare name");
    assert!(
        g.edges
            .iter()
            .any(|e| e.kind == marco_graph::EdgeKind::Calls && e.from == "fn:src/model.rs:close_order" && e.to == "fn:src/model.rs:Order.close")
    );
}

#[test]
fn recordset_columns_take_the_fields_the_caller_serializes() {
    let schema = "CREATE TYPE job_state AS ENUM ('created', 'active', 'completed');\nCREATE TABLE job (id int, name text, state job_state NOT NULL DEFAULT 'created');\n";
    let plans = r#"
export function insertJobs(schema: string) {
  return `INSERT INTO job (name, state)
    SELECT j.name, COALESCE(j.state, 'created')
    FROM json_to_recordset($2::json) AS k (state text), json_to_recordset($1::json) AS j (name text, state text)`
}
export function start() { return "UPDATE job SET state = 'active' WHERE state = 'created'" }
export function finish() { return "UPDATE job SET state = 'completed' WHERE state = 'active'" }
"#;
    let caller = r#"
import * as plans from './plans'
export function build(schema: string, bridge: boolean) {
  const jobs: unknown[] = []
  jobs.push({ name: 'a' })
  const other = () => { const jobs: unknown[] = []; jobs.push({ name: 'c', state: 'active' }); return jobs }
  ;[1].forEach(() => { if (bridge) jobs.push({ name: 'b', state: 'completed' }); const inner = () => { const jobs = [] } })
  return { text: plans.insertJobs(schema), values: [JSON.stringify(jobs)] }
}
"#;
    let g = index_sources(&[("migrations/1.sql", schema), ("src/plans.ts", plans), ("src/caller.ts", caller)], &[]).unwrap();
    let names: Vec<_> = g
        .state_machines
        .iter()
        .map(|m| (m.name.clone(), m.transitions.iter().map(|t| (t.trigger.clone(), t.to.clone())).collect::<Vec<_>>()))
        .collect();
    let m = g.state_machines.iter().find(|m| m.name == "job.state").unwrap_or_else(|| panic!("{names:?}"));
    let insert = m.transitions.iter().find(|t| t.trigger == "insertJobs").expect("the insert");
    let mut to = insert.to.clone();
    to.sort();
    assert_eq!(to, vec!["completed", "created"], "`j.state` from `j`'s fields, and COALESCE's fallback; not a push onto another `jobs`");
    assert!(initial(m).contains(&"completed"), "fields of records the caller builds are where new rows start");
}

#[test]
fn go_typed_constants_and_struct_fields_make_a_machine() {
    let models = r#"
package models

type StatusValue string

const (
	StatusPending StatusValue = "pending"
	StatusRunning StatusValue = "running"
	StatusSuccess StatusValue = "success"
	StatusFailure StatusValue = "failure"
	StatusKilled  StatusValue = "killed"
)

type Kind int

const (
	KindA Kind = iota
	KindB
)

type Step struct {
	ID    int64
	State StatusValue
}
"#;
    let pipeline = r#"
package pipeline

import "example.com/app/models"

func New() *models.Step {
	return &models.Step{State: models.StatusPending}
}

func (r *Runner) Start(step *models.Step) {
	if step.State != models.StatusPending {
		return
	}
	step.State = models.StatusRunning
}

func Finish(step *models.Step, err error) {
	switch step.State {
	case models.StatusRunning:
		state := models.StatusSuccess
		if err != nil {
			state = models.StatusFailure
		}
		step.State = state
	}
}

func Kill(step *models.Step) {
	if step.State == models.StatusPending || step.State == models.StatusRunning {
		step.State = models.StatusValue("killed")
	}
}

func Reset(step *models.Step, v models.StatusValue) {
	step.State = v
}
"#;
    let g = index_sources(&[("models/step.go", models), ("pipeline/run.go", pipeline), ("pipeline/run_test.go", pipeline)], &[]).unwrap();
    let m = machine(&g, "StatusValue");
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let states: Vec<String> = m.states.iter().map(|s| s.value.clone()).collect();
    assert_eq!(states, v(&["pending", "running", "success", "failure", "killed"]), "string constants give their stored values");
    let pair = |trigger: &str| {
        let ts: Vec<_> = m.transitions.iter().filter(|t| t.trigger == trigger).collect();
        assert_eq!(ts.len(), 1, "{trigger}: one write, tests skipped");
        (ts[0].from.clone(), ts[0].to.clone())
    };
    assert_eq!(pair("New"), (v(&[]), v(&["pending"])), "a composite literal creates");
    assert_eq!(pair("Start"), (v(&["pending"]), v(&["running"])), "an early return leaves only the other states");
    assert_eq!(pair("Finish"), (v(&["running"]), v(&["success", "failure"])), "a switch case, and a local's last binding");
    assert_eq!(pair("Kill"), (v(&["pending", "running"]), v(&["killed"])), "`||` of checks, and a conversion");
    assert_eq!(pair("Reset"), (v(&["*"]), v(&["*"])), "a parameter cannot be followed");
    assert!(g.state_machines.iter().all(|m| m.name != "Kind"), "a type no field holds is not a machine");
}

#[test]
fn go_follows_packages_callers_and_values_built_in_place() {
    let model = r#"
package model

type Status string

const (
	Pending Status = "pending"
	Running Status = "running"
	Blocked Status = "blocked"
	Killed  Status = "killed"
	Done    Status = "done"
)

type Job struct {
	Status Status
}
"#;
    let report = r#"
package report

type Job struct {
	Status string
}

func Summary(s string) *Job {
	return &Job{Status: s}
}
"#;
    let jobs = r#"
package jobs

import "example.com/app/model"

func Build(blocked bool) *model.Job {
	job := &model.Job{Status: model.Pending}
	if blocked {
		job.Status = model.Blocked
	}
	return job
}

func Saved(store Store) {
	job := &model.Job{Status: model.Pending}
	store.Save(job)
	job.Status = model.Running
}

func markRunning(job model.Job) {
	job.Status = model.Running
}

func kill(job *model.Job, state model.Status) {
	job.Status = state
}

func Start(job *model.Job) {
	if job.Status == model.Pending {
		markRunning(*job)
	}
}

func Cancel(job *model.Job, quiet bool) {
	if job.Status != model.Pending && job.Status != model.Running {
		return
	}
	state := model.Killed
	if quiet {
		state = model.Done
	}
	kill(job, state)
}

func Step(job *model.Job) {
	switch job.Status {
	case model.Pending:
		job.Status = model.Running
		if job.Status == model.Running {
			job.Status = model.Done
		}
	case model.Running:
	default:
		return
	}
	job.Status = model.Killed
}

func Copy(dst *Other, src *model.Job) {
	dst.Status = src.Status
}
"#;
    let g = index_sources(&[("model/job.go", model), ("report/report.go", report), ("jobs/jobs.go", jobs)], &[]).unwrap();
    let m = machine(&g, "Status");
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let pairs = |trigger: &str| m.transitions.iter().filter(|t| t.trigger == trigger).map(|t| (t.from.clone(), t.to.clone())).collect::<Vec<_>>();
    assert!(pairs("Summary").is_empty(), "report.Job is not model.Job");
    assert!(pairs("Copy").is_empty(), "a struct of unknown type with a value that is not a state");
    assert_eq!(pairs("Build"), vec![(v(&[]), v(&["pending"])), (v(&[]), v(&["blocked"]))], "set while the value is still being built");
    assert_eq!(pairs("Saved")[1], (v(&["*"]), v(&["running"])), "once handed to a call, it is an update");
    assert_eq!(pairs("markRunning"), vec![(v(&["pending"]), v(&["running"]))], "the check at the call site, on the argument's field");
    assert_eq!(pairs("kill"), vec![(v(&["pending", "running"]), v(&["killed", "done"]))], "the values the caller passes");
    let step = pairs("Step");
    assert_eq!(step[0], (v(&["pending"]), v(&["running"])));
    assert_eq!(step[1], (v(&["pending"]), v(&["done"])), "a check after a write here says nothing of the stored state");
    assert_eq!(step[2], (v(&["pending", "running"]), v(&["killed"])), "the cases that leave a switch whose default returns");
}

#[test]
fn go_scopes_closures_fallthrough_and_aliased_packages() {
    let p = r#"
package p

type Status string

const (
	Pending Status = "pending"
	Running Status = "running"
	Done    Status = "done"
)

type Job struct {
	Status Status
}

func Shadow(j *Job) {
	Done := Pending
	j.Status = Done
}

func Closure(j *Job) {
	state := Pending
	later := func() { state = Done }
	_ = later
	j.Status = state
}

func Block(j *Job, ok bool) {
	state := Pending
	if ok {
		state := Running
		_ = state
	}
	j.Status = state
}

func Fall(j *Job) {
	switch j.Status {
	case Pending:
		fallthrough
	case Running:
		j.Status = Done
	}
}

func Init(j *Job) {
	if j.Status = Running; j.Status != Running {
		return
	}
	j.Status = Done
}

func Set(j *Job, state Status) {
	j.Status = state
}

func Local(j *Job) {
	Set(j, Pending)
}
"#;
    let q = r#"
package q

type Status string

const (
	A Status = "a"
	B Status = "b"
)
"#;
    let client = r#"
package client

import alias "example.com/app/p"

func Use(j *alias.Job) {
	alias.Set(j, alias.Done)
}
"#;
    let g = index_sources(&[("p/status.go", p), ("q/status.go", q), ("client/client.go", client)], &[]).unwrap();
    let m =
        g.state_machines.iter().find(|m| m.name == "Status" && m.states.iter().any(|s| s.value == "pending")).expect("p.Status, despite q.Status");
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let pair = |trigger: &str| {
        let t = m.transitions.iter().find(|t| t.trigger == trigger).unwrap_or_else(|| panic!("{trigger}"));
        (t.from.clone(), t.to.clone())
    };
    assert_eq!(pair("Shadow").1, v(&["pending"]), "a local shadows the constant");
    assert_eq!(pair("Closure").1, v(&["*"]), "a closure may reassign the local");
    assert_eq!(pair("Block").1, v(&["pending"]), "a declaration in an inner block is another variable");
    assert_eq!(pair("Fall").0, v(&["pending", "running"]), "a case falls through into the write");
    assert_eq!(pair("Init").0, v(&["*"]), "the initializer writes before the check");
    assert_eq!(pair("Set").1, v(&["pending", "done"]), "a caller importing the package under an alias");
}

#[test]
fn go_routes_reach_the_writes_through_calls() {
    let model = r#"
package model

type Status string

const (
	Pending Status = "pending"
	Running Status = "running"
)

type Job struct {
	Status Status
}

func (j *Job) Start() {
	j.Status = Running
}
"#;
    let api = r#"
package api

import (
	"github.com/gin-gonic/gin"
	"example.com/app/model"
)

func StartJob(c *gin.Context) {
	job := load(c)
	job.Start()
}

func load(c *gin.Context) *model.Job {
	return &model.Job{Status: model.Pending}
}
"#;
    let router = r#"
package router

import (
	"net/http"

	"github.com/gin-gonic/gin"
	"example.com/app/api"
)

func Load(e *gin.Engine, mux *http.ServeMux) {
	base := e.Group("/api")
	jobs := base.Group("/jobs/:id")
	{
		jobs.POST("/start", auth, api.StartJob)
	}
	mux.HandleFunc("POST /jobs/{id}/start", api.StartJob)
	e.GET("/health", func(c *gin.Context) {})
}
"#;
    let g = index_sources(&[("model/job.go", model), ("api/jobs.go", api), ("router/router.go", router)], &[]).unwrap();
    let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();
    assert!(ids.contains(&"endpoint:http:POST /api/jobs/:id/start"), "{ids:?}");
    assert!(ids.contains(&"endpoint:http:POST /jobs/:id/start"), "Go 1.22 pattern");
    let edge = |from: &str, to: &str| g.edges.iter().any(|e| e.from.ends_with(from) && e.to.ends_with(to));
    assert!(edge("POST /api/jobs/:id/start", "api/jobs.go:StartJob"));
    assert!(edge("api/jobs.go:StartJob", "model/job.go:Job.Start"), "a method of the receiver's type");
    assert!(g.edges.iter().any(|e| e.from.ends_with("model/job.go:Job.Start") && format!("{:?}", e.kind) == "Writes"));
}

#[test]
fn go_root_packages_scoped_prefixes_and_handler_positions() {
    let root = r#"
package demo

type Status string

const (
	Ready Status = "ready"
	Done  Status = "done"
)

type Job struct {
	Status Status
}

func Set(j *Job, s Status) {
	j.Status = s
}

func Local(j *Job) {
	Set(j, Ready)
}

func (j *Job) Finish() {
	j.Status = Done
}
"#;
    let worker = r#"
package worker

import d "example.com/demo"

func Run(j *d.Job) {
	d.Set(j, d.Done)
}
"#;
    let routes = r#"
package api

import (
	"net/http"

	"github.com/gin-gonic/gin"
	"github.com/go-chi/chi/v5"
	d "example.com/demo"
)

func finish(c *gin.Context) {
	var j d.Job
	j.Finish()
}

func other(w http.ResponseWriter, r *http.Request) {
	var j d.Job
	j.Finish()
}

func Register(r, e2 *gin.Engine, root, side chi.Router, mux *http.ServeMux) {
	api := r.Group("/public")
	{
		api := r.Group("/private")
		_ = api
	}
	api.GET("/items", finish)
	later := func() {
		api.POST("/later", finish)
	}
	later()
	moved := e2.Group("/old")
	register := func() { moved.GET("/moved", finish) }
	moved = e2.Group("/new")
	register()
	root.Route("/v1", func(sub chi.Router) {
		side.Get("/health", other)
		sub.Get("/ping", other)
	})
	finish := other
	mux.HandleFunc("/shadow", finish)
}
"#;
    let echo = r#"
package web

import (
	"github.com/labstack/echo/v4"
	d "example.com/demo"
)

func handler(c echo.Context) error {
	var j d.Job
	j.Finish()
	return nil
}

func middleware(next echo.HandlerFunc) echo.HandlerFunc { return next }

func Register(e *echo.Echo) {
	e.GET("/items", handler, middleware)
}
"#;
    let g = index_sources(
        &[
            ("go.mod", "module example.com/demo\n\ngo 1.22\n"),
            ("status.go", root),
            ("worker/run.go", worker),
            ("api/routes.go", routes),
            ("web/routes.go", echo),
        ],
        &[],
    )
    .unwrap();
    let m = machine(&g, "Status");
    let set = m.transitions.iter().find(|t| t.trigger == "Set").expect("Set");
    assert_eq!(set.to, vec!["ready".to_string(), "done".to_string()], "a caller importing a root package");
    let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();
    for id in ["endpoint:http:GET /public/items", "endpoint:http:POST /public/later", "endpoint:http:GET /health", "endpoint:http:GET /v1/ping"] {
        assert!(ids.contains(&id), "{id}: {ids:?}");
    }
    assert!(!ids.iter().any(|i| i.ends_with("/shadow")), "a local function value is not the declaration of its name");
    assert!(!ids.iter().any(|i| i.ends_with("/old/moved")), "a captured router reassigned later has no one prefix");
    let serves = |from: &str, to: &str| g.edges.iter().any(|e| e.from == from && e.to.ends_with(to));
    assert!(serves("endpoint:http:GET /items", "web/routes.go:handler"), "echo's handler comes before its middleware");
}

#[test]
fn go_an_external_package_of_the_same_name_leaves_callers_unknown() {
    let root = r#"
package status

type Value string

const (
	Ready Value = "ready"
	Done  Value = "done"
)

type Job struct {
	State Value
}

func Set(j *Job, v Value) {
	j.State = v
}

func Local(j *Job) {
	Set(j, Ready)
}
"#;
    let api = r#"
package api

import external "example.org/dependency/status"

func Run(j *external.Job) {
	external.Set(j, external.Other)
}
"#;
    let g = index_sources(&[("status.go", root), ("api/run.go", api)], &[]).unwrap();
    let m = machine(&g, "Value");
    let set = m.transitions.iter().find(|t| t.trigger == "Set").expect("Set");
    assert_eq!(set.to, vec!["*".to_string()], "without go.mod, the import may or may not be this package");
    let g = index_sources(
        &[("go.mod", "module example.com/app\n"), ("status.go", root), ("model/model.go", "package model\n"), ("api/run.go", api)],
        &[],
    )
    .unwrap();
    let m = machine(&g, "Value");
    let set = m.transitions.iter().find(|t| t.trigger == "Set").expect("Set");
    assert_eq!(set.to, vec!["ready".to_string()], "go.mod shows the import is another module");
}

#[test]
fn route_triggers_keep_their_path_in_labels() {
    assert_eq!(crate::export::mermaid_label("POST /orders/:id/pay, mutation:x"), "POST /orders/{id}/pay, mutation x");
    assert_eq!(crate::export::mermaid_label("GET /a/:b_c"), "GET /a/{b_c}");
}

#[test]
fn zig_enums_fields_and_guarded_writes_make_a_machine() {
    let model = r#"
const std = @import("std");

pub const State = enum(u8) { idle, running, done, failed };

const Color = enum { red, green };

pub const Job = struct {
    name: []const u8,
    state: State = .idle,

    pub fn start(self: *Job) !void {
        if (self.state != .idle) return error.Busy;
        self.state = .running;
    }

    pub fn finish(self: *Job, ok: bool) void {
        switch (self.state) {
            .running => self.state = if (ok) .done else .failed,
            else => {},
        }
    }

    pub fn retry(self: *Job) void {
        if (self.state == .failed or self.state == .done) {
            const next: State = State.idle;
            self.state = next;
        }
    }

    pub fn cancel(self: *Job) void {
        if (!(self.state == .done)) {
            self.state = .failed;
        } else {
            return;
        }
    }
};

pub fn make(name: []const u8) Job {
    return Job{ .name = name, .state = .running };
}

pub fn force(j: *Job, s: State) void {
    j.state = s;
}

pub fn fresh() Job {
    return .{ .name = "", .state = .idle };
}

test "start" {
    var j = Job{ .name = "x" };
    j.state = .done;
}
"#;
    let g = index_sources(&[("src/job.zig", model), ("zig-out/gen/job.zig", model)], &[]).unwrap();
    let m = machine(&g, "State");
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let states: Vec<String> = m.states.iter().map(|s| s.value.clone()).collect();
    assert_eq!(states, v(&["idle", "running", "done", "failed"]));
    let pair = |trigger: &str| {
        let ts: Vec<_> = m.transitions.iter().filter(|t| t.trigger == trigger).collect();
        assert_eq!(ts.len(), 1, "{trigger}: one write, tests and build output skipped");
        (ts[0].from.clone(), ts[0].to.clone())
    };
    assert_eq!(pair("start"), (v(&["idle"]), v(&["running"])), "an early return leaves only the other states");
    assert_eq!(pair("finish"), (v(&["running"]), v(&["done", "failed"])), "a switch arm, and both arms of an if");
    assert_eq!(pair("retry"), (v(&["done", "failed"]), v(&["idle"])), "`or` of checks, and a typed local");
    assert_eq!(pair("cancel"), (v(&["idle", "running", "failed"]), v(&["failed"])), "a negated check");
    assert_eq!(pair("make"), (v(&[]), v(&["running"])), "a struct initializer creates");
    assert_eq!(pair("fresh"), (v(&[]), v(&["idle"])), "an anonymous initializer takes the return type");
    assert_eq!(pair("force"), (v(&["*"]), v(&["*"])), "a parameter cannot be followed");
    assert!(g.state_machines.iter().all(|m| m.name != "Color"), "an enum no field holds is not a machine");
}

#[test]
fn zig_nested_enums_of_one_name_resolve_by_scope() {
    let src = r#"
const Lexer = struct {
    state: State = .start,
    const State = enum { start, word, _ };

    fn step(self: *Lexer) void {
        switch (self.state) {
            .start => self.state = .word,
            .word => self.state = .start,
            else => unreachable,
        }
    }
};

const Parser = struct {
    state: State = .head,
    const State = enum { head, body };

    fn step(self: *Parser) void {
        if (self.state == .head) self.state = .body;
    }
};
"#;
    let g = index_sources(&[("src/scan.zig", src)], &[]).unwrap();
    let states = |file_line: &str| {
        let m = g.state_machines.iter().find(|m| m.name == "State" && m.states.iter().any(|s| s.value == file_line)).expect(file_line);
        m.states.iter().map(|s| s.value.clone()).collect::<Vec<_>>()
    };
    assert_eq!(states("start"), ["start", "word"], "`_` is not a tag");
    assert_eq!(states("head"), ["head", "body"], "each field takes the enum declared beside it");
}

#[test]
fn zig_writes_reset_priors_and_locals_take_every_binding() {
    let src = r#"
const State = enum { idle, busy, done };

const Job = struct {
    state: State = .idle,

    fn run(self: *Job) void {
        if (self.state == .idle) {
            self.state = .busy;
            self.state = .done;
        }
    }

    fn pick(self: *Job, flag: bool) void {
        var next: State = .idle;
        if (flag) next = .busy;
        self.state = next;
    }
};

const A = struct {
    state: Phase = .one,
    const Phase = enum { one, two };
    fn go(self: *A) void { self.state = .two; }
};

const B = struct {
    state: Phase = .x,
    const Phase = enum { x, y };
    fn go(self: *B) void { self.state = .y; }
};
"#;
    let g = index_sources(&[("main.zig", src)], &[]).unwrap();
    let m = machine(&g, "State");
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut run: Vec<_> = m.transitions.iter().filter(|t| t.trigger == "run").map(|t| (t.from.clone(), t.to.clone())).collect();
    run.sort();
    assert_eq!(run, [(v(&["busy"]), v(&["done"])), (v(&["idle"]), v(&["busy"]))], "a write earlier in the block is the prior state");
    let pick: Vec<_> = m.transitions.iter().filter(|t| t.trigger == "pick").map(|t| t.to.clone()).collect();
    assert_eq!(pick, [v(&["idle", "busy"])], "a reassigned local may hold either value");
    let mut ids: Vec<&str> = g.state_machines.iter().filter(|m| m.name == "Phase").map(|m| m.id.as_str()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 2, "same-name enums in one file get distinct ids: {ids:?}");
}

#[test]
fn zig_routes_reach_the_writes_through_calls_and_imports() {
    // A file that is a struct: fields at the top, `Self` for its methods.
    let job = r#"
const Self = @This();
pub const State = enum { queued, running, done };

state: State = .queued,
id: u64,

pub fn start(self: *Self) void {
    if (self.state != .queued) return;
    self.state = .running;
}
"#;
    let service = r#"
const Job = @import("../model/Job.zig");

pub const Service = struct {
    jobs: []Job,

    pub fn begin(self: *Service, id: usize) void {
        self.jobs[id].start();
        self.log(id);
    }

    fn log(self: *Service, id: usize) void {
        _ = self;
        _ = id;
    }
};
"#;
    let server = r#"
const httpz = @import("httpz");
const svc = @import("service/jobs.zig");

pub fn main() !void {
    var router = try server.router(.{});
    router.post("/api/jobs/:id/start", startJob, .{});
    router.get("/health", health, .{});
}

fn startJob(app: *svc.Service, req: *httpz.Request, res: *httpz.Response) !void {
    app.begin(0);
}

fn health(req: *httpz.Request, res: *httpz.Response) !void {}
"#;
    let g = index_sources(&[("src/model/Job.zig", job), ("src/service/jobs.zig", service), ("src/server.zig", server)], &[]).unwrap();
    let m = machine(&g, "State");
    assert_eq!(m.transitions.iter().filter(|t| t.trigger == "start").count(), 1, "a file struct's field, written through `Self`");
    let ids: Vec<&str> = g.nodes.iter().map(|n| n.id.as_str()).collect();
    assert!(ids.contains(&"endpoint:http:POST /api/jobs/:id/start"), "{ids:?}");
    let edge = |from: &str, to: &str| g.edges.iter().any(|e| e.from.ends_with(from) && e.to.ends_with(to));
    assert!(edge("POST /api/jobs/:id/start", "src/server.zig:startJob"));
    assert!(edge("src/server.zig:startJob", "src/service/jobs.zig:Service.begin"), "a parameter typed through an imported file");
    assert!(edge("src/service/jobs.zig:Service.begin", "src/model/Job.zig:Job.start"), "the only method of that name");
    assert!(g.edges.iter().any(|e| e.from.ends_with("src/model/Job.zig:Job.start") && format!("{:?}", e.kind) == "Writes"));
    assert!(!ids.iter().any(|i| i.ends_with("Service.log")), "a call that reaches no state is pruned");
}

#[test]
fn zig_generic_structs_and_asserts_guard_the_write() {
    let src = r#"
const std = @import("std");
const assert = std.debug.assert;

pub const Status = enum { normal, view_change, recovering };

pub fn ReplicaType(comptime T: type) type {
    return struct {
        const Replica = @This();

        status: Status = .recovering,

        fn to_normal(self: *Replica) void {
            assert(self.status == .view_change);
            self.status = .normal;
        }

        fn to_view_change(self: *Replica) void {
            std.debug.assert(self.status == .normal or self.status == .recovering);
            self.status = .view_change;
        }
    };
}
"#;
    let g = index_sources(&[("src/replica.zig", src), ("src/tests/replica_tests.zig", src)], &[]).unwrap();
    let m = machine(&g, "Status");
    let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(m.holders, ["holder:Replica.status"], "named by its @This() alias; tests skipped");
    let pair = |trigger: &str| {
        let t = m.transitions.iter().find(|t| t.trigger == trigger).expect(trigger);
        (t.from.clone(), t.to.clone())
    };
    assert_eq!(pair("to_normal"), (v(&["view_change"]), v(&["normal"])));
    assert_eq!(pair("to_view_change"), (v(&["normal", "recovering"]), v(&["view_change"])), "std.debug.assert with `or`");
}

#[test]
fn zig_a_switch_on_the_field_as_the_value_takes_its_arms() {
    let src = r#"
const Status = enum { initialized, shutdown, exiting_success, exiting_failure };

status: Status = .initialized,

fn shutdown(server: *@This()) void {
    server.status = .shutdown;
}

fn exit(server: *@This()) void {
    server.status = switch (server.status) {
        .initialized => .exiting_failure,
        .shutdown => .exiting_success,
        else => unreachable,
    };
}
"#;
    let g = index_sources(&[("src/Server.zig", src)], &[]).unwrap();
    let m = machine(&g, "Status");
    let mut arms: Vec<(Vec<String>, Vec<String>)> =
        m.transitions.iter().filter(|t| t.trigger == "exit").map(|t| (t.from.clone(), t.to.clone())).collect();
    arms.sort();
    let v = |s: &str| vec![s.to_string()];
    assert_eq!(arms, [(v("initialized"), v("exiting_failure")), (v("shutdown"), v("exiting_success"))], "one transition per arm");
}

#[test]
fn zig_same_named_file_structs_and_qualified_receivers() {
    let a = "const State = enum { open, done };\nstate: State = .open,\npub fn close(self: *@This()) void { self.state = .done; }\n";
    let b = "const State = enum { idle, busy };\nstate: State = .idle,\npub fn close(self: *@This()) void { self.state = .busy; }\n";
    let entry = r#"
const httpz = @import("httpz");
const jobs = @import("jobs.zig");
fn finish(job: *jobs.Job, req: *httpz.Request) void { job.close(); }
pub fn main() void { router.post("/finish", finish, .{}); }
"#;
    let jobs = "const a = @import(\"a/Job.zig\");\npub const Job = struct {\n    id: u64,\n    pub fn close(self: *Job, inner: *a) void { _ = self; inner.close(); }\n};\n";
    let g = index_sources(&[("src/a/Job.zig", a), ("src/b/Job.zig", b), ("src/jobs.zig", jobs), ("src/entry.zig", entry)], &[]).unwrap();
    let to = |first: &str| {
        let m = g.state_machines.iter().find(|m| m.states.iter().any(|s| s.value == first)).expect(first);
        m.transitions.iter().map(|t| t.to.clone()).collect::<Vec<_>>()
    };
    assert_eq!(to("open"), [vec!["done".to_string()]], "each file struct keeps its own enum");
    assert_eq!(to("idle"), [vec!["busy".to_string()]]);
    let edge = |from: &str, to: &str| g.edges.iter().any(|e| e.from.ends_with(from) && e.to.ends_with(to));
    assert!(edge("src/entry.zig:finish", "src/jobs.zig:Job.close"), "`*jobs.Job` resolves through the import, among three `close` methods");
}

/// `interface CardClient extends CardApi`: the mappings are the parent's, the
/// address is the client's.
#[test]
fn feign_clients_send_the_requests_they_inherit() {
    let requests = |sources: &[(&str, &str)]| {
        let g = index_sources(sources, &[]).unwrap();
        let mut out: Vec<String> = g
            .edges
            .iter()
            .filter(|e| e.kind == marco_graph::EdgeKind::Requests)
            .map(|e| {
                let code = e.attrs["code"].as_str().unwrap_or_default().to_string();
                format!("{code} -> {}", e.to.trim_start_matches("endpoint:http:"))
            })
            .collect();
        out.sort();
        out
    };
    let cards = r#"
@RestController
@RequestMapping("/api")
public class CardController {
    @GetMapping("/cards") public List<Card> all() { return null; }
    @GetMapping("/cards/{id}") public Card one(@PathVariable Long id) { return null; }
    @GetMapping("/by-owner") public List<Card> owned(Long owner) { return null; }
    @PostMapping("/v2/cards") public void add(Card card) { }
}
"#;
    let api = r#"
package shop.api;
@RequestMapping("/api")
public interface CardApi extends Base<Card> {
    String PREFIX = "/cards";
    @GetMapping(PREFIX) List<Card> find();
    @GetMapping("/by-owner") List<Card> find(Long owner);
    @PostMapping("/old") void add(Card card);
    @GetMapping(Elsewhere.PATH) Card lost();
}
"#;
    let base = "package shop.api;\npublic interface Base<T> { @GetMapping(\"/cards/{id}\") T get(Long id); }\n";
    let client = r#"
package shop.web;
import shop.api.CardApi;
@FeignClient(name = "cards")
public interface CardClient extends CardApi {
    @PostMapping("/v2/cards") void add(Card card);
}
"#;
    let page = r#"
package shop.web;
@Service
public class Page {
    private CardClient cards;
    public void show() { cards.find(); cards.find(1L); cards.get(2L); cards.add(null); cards.lost(); }
}
"#;
    // Another module's copy of the interface, with other paths.
    let copy = api.replace("/by-owner", "/other").replace("\"/cards\"", "\"/wrong\"");
    let want = [
        "cards.add(null) -> POST /api/v2/cards",
        "cards.find() -> GET /api/cards",
        "cards.find(1L) -> GET /api/by-owner",
        "cards.get(2L) -> GET /api/cards/:id",
        "cards.lost() -> GET http://cards/api/{**}",
    ];
    let java = [
        ("cards/pom.xml", ""),
        ("cards/src/main/java/CardController.java", cards),
        ("cards/src/main/java/shop/api/CardApi.java", copy.as_str()),
        ("web/pom.xml", ""),
        ("web/src/main/java/shop/api/CardApi.java", api),
        ("web/src/main/java/shop/api/Base.java", base),
        ("web/src/main/java/shop/web/CardClient.java", client),
        ("web/src/main/java/shop/web/Page.java", page),
    ];
    assert_eq!(requests(&java), want);

    let kotlin = r#"
package shop.web
interface Base<T> { @GetMapping("/cards/{id}") fun get(id: Long): T }
@RequestMapping("/api")
interface CardApi : Base<Card> {
    @GetMapping("/cards") fun find(): List<Card>
    @GetMapping("/by-owner") fun find(owner: Long): List<Card>
    @PostMapping("/old") fun add(card: Card?)
    @GetMapping(Elsewhere.PATH) fun lost(): Card
}
@FeignClient(name = "cards")
interface CardClient : CardApi {
    @PostMapping("/v2/cards") override fun add(card: Card?)
}
@Service
class Page(private val cards: CardClient) {
    fun show() { cards.find(); cards.find(1L); cards.get(2L); cards.add(null); cards.lost() }
}
"#;
    let kotlin =
        [("cards/pom.xml", ""), ("cards/src/main/java/CardController.java", cards), ("web/pom.xml", ""), ("web/src/main/kotlin/Page.kt", kotlin)];
    assert_eq!(requests(&kotlin), want);
}

/// Compose `links` between two application services, where nothing else says how
/// they talk. `depends_on` may only order their start, so it draws nothing.
#[test]
fn compose_links_stand_in_for_calls_that_are_not_found() {
    let compose = r#"
services:
  gateway:
    build: ./gateway
    links: ["orders:shop", billing, redis, kafka, gateway, gone]
    depends_on: [users]
  orders:
    build: ./orders
    links:
      - billing
  billing:
    build: ./billing
  users:
    build: ./users
  redis:
    image: redis:7
  kafka:
    image: bitnami/kafka:3
    links: [orders]
"#;
    // Another project with a service of the same name.
    let other = "services:\n  billing:\n    build: ./own\n  page:\n    build: ./page\n    links: [billing]\n";
    let call = r#"import express from "express";
export async function pay() { await fetch("http://billing/pay", { method: "POST" }); }
"#;
    let served = r#"import express from "express";
const app = express();
app.post("/pay", (req, res) => { res.json({}); });
"#;
    let files = [
        ("docker-compose.yml", compose),
        ("shop/docker-compose.yml", other),
        ("orders/pay.ts", call),
        ("billing/server.ts", served),
        // `away` is in neither project of that name, and `orders` is another one's here.
        (
            "alone/docker-compose.yml",
            "services:\n  away:\n    build: ./away\n    links: [users]\n  orders:\n    image: acme/orders\n  near:\n    build: ./near\n    links: [orders, \"${PEER:-away}\"]\n",
        ),
    ];
    let g = index_sources(&files, &[]).unwrap();
    let mut got: Vec<String> = g
        .edges
        .iter()
        .filter(|e| e.kind == marco_graph::EdgeKind::Requests)
        .map(|e| {
            let via = e.attrs.get("via").and_then(|v| v.as_str()).unwrap_or_default();
            format!(
                "{} -> {} {via} {:?} {}",
                e.from.trim_start_matches("service:"),
                e.to.trim_start_matches("service:"),
                e.provenance.confidence,
                e.locations[0].line
            )
        })
        .collect();
    got.sort();
    // The call in the code already links orders to billing.
    let want = [
        "fn:orders/pay.ts:pay -> endpoint:http:POST /pay  High 2",
        "gateway -> billing compose Medium 5",
        "gateway -> orders compose Medium 5",
        "near -> away compose Medium 9",
        "page -> shop/billing compose Medium 6",
    ];
    assert_eq!(got, want);
    assert!(crate::export::markdown(&g, true).contains("(linked in compose, no call found)"));

    // An event that several services handle links the publisher to each, and a call
    // whose URL names a service goes there, though no endpoint fits.
    let compose = "services:\n  orders:\n    build: ./orders\n    links: [billing, stock, audit]\n  audit:\n    build: ./audit\n  billing:\n    build: ./billing\n  stock:\n    build: ./stock\n";
    let listen = |name: &str| format!("@Service\npublic class {name} {{ @KafkaListener(topics = \"paid\") public void on(String m) {{ }} }}\n");
    let publish = "@Service\npublic class Orders {\n private KafkaTemplate<String, String> kafka;\n private RestTemplate rest;\n public void pay() { kafka.send(\"paid\", \"x\"); rest.getForObject(\"http://stock/none\", String.class); }\n}\n";
    let (audit, billing) = (listen("Audit"), listen("Billing"));
    let files = [
        ("docker-compose.yml", compose),
        ("orders/src/main/java/Orders.java", publish),
        ("audit/src/main/java/Audit.java", audit.as_str()),
        ("billing/src/main/java/Billing.java", billing.as_str()),
    ];
    let g = index_sources(&files, &[]).unwrap();
    let linked = g.edges.iter().filter(|e| e.attrs.get("via").is_some_and(|v| v == "compose"));
    assert_eq!(linked.map(|e| (e.from.as_str(), e.to.as_str())).collect::<Vec<_>>(), []);
    assert!(crate::export::markdown(&g, true).contains("(no matching endpoint in stock)"));
}

/// A call that fits no route is for a service only when every reading of its URL
/// names that one.
#[test]
fn a_call_that_fits_no_route_is_for_the_service_its_url_names() {
    let called = |env: &str, url: &str| {
        let compose = format!(
            "services:\n  web:\n    build: ./web\n    environment:\n      A: b\n{env}  billing:\n    build: ./billing\n    ports: [\"8080:80\"]\n  stripe:\n    build: ./stripe\n"
        );
        let code = format!("export async function pay() {{ await fetch({url}); }}\n");
        let g = index_sources(&[("docker-compose.yml", &compose), ("web/pay.ts", &code)], &[]).unwrap();
        let e = g.edges.iter().find(|e| e.kind == marco_graph::EdgeKind::Requests).unwrap();
        e.attrs.get("service").and_then(|s| s.as_str()).map(str::to_string)
    };
    let billing = Some("service:billing".to_string());
    assert_eq!(called("", r#""http://billing/none""#), billing);
    assert_eq!(called("", r#""http://billing.shop/none""#), billing);
    assert_eq!(called("", r#""http://localhost:8080/none""#), None);
    assert_eq!(called("", r#""https://stripe.com/v1/charges""#), None);
    let by_env = "`${process.env.PAY_URL}/none`";
    assert_eq!(called("      PAY_URL: http://billing\n", by_env), billing);
    // Two values: another place, the machine itself, another service's port.
    let both = |other: &str| {
        let env = format!("PAY_URL={other}\n");
        let compose = "services:\n  web:\n    build: ./web\n    environment:\n      PAY_URL: http://billing\n  billing:\n    build: ./billing\n    ports: [\"8080:80\"]\n  stripe:\n    build: ./stripe\n    ports: [\"9000:80\"]\n";
        let code = format!("export async function pay() {{ await fetch({by_env}); }}\n");
        let g = index_sources(&[("docker-compose.yml", compose), ("web/.env.example", &env), ("web/pay.ts", &code)], &[]).unwrap();
        let e = g.edges.iter().find(|e| e.kind == marco_graph::EdgeKind::Requests).unwrap();
        assert!(e.attrs["resolvedUrl"].as_str().unwrap().contains(" | "), "both values are read");
        e.attrs.get("service").and_then(|s| s.as_str()).map(str::to_string)
    };
    assert_eq!(both("https://api.stripe.com"), None);
    assert_eq!(both("http://localhost:1234"), billing);
    assert_eq!(both("http://localhost:8080"), billing);
    assert_eq!(both("http://localhost:9000"), None);
}

/// Which interface a Feign client inherits from, whose prefix counts, and which
/// of several methods a call means: a wrong path is worse than none.
#[test]
fn feign_inheritance_follows_imports_prefixes_and_overrides() {
    // Java and Kotlin: the interfaces, then what `cards.<call>` requests.
    let check = |lang: &str, types: &[(&str, &str)], call: &str, want: &[&str]| {
        let kotlin = lang == "kt";
        let user = if kotlin {
            format!("package shop\nclass Use(val cards: CardClient) {{ fun go() {{ cards.{call} }} }}")
        } else {
            format!("package shop;\nclass Use {{ CardClient cards; void go() {{ cards.{call}; }} }}")
        };
        let files: Vec<(String, String)> = types
            .iter()
            .map(|(package, body)| {
                let name = body.split("interface ").nth(1).unwrap().split([' ', '<']).next().unwrap();
                let end = if kotlin { "" } else { ";" };
                (format!("{package}/src/main/{lang}/{package}/{name}.{lang}"), format!("package {package}{end}\n{body}"))
            })
            .chain([(format!("shop/src/main/{lang}/shop/Use.{lang}"), user)])
            .collect();
        let files: Vec<(&str, &str)> = files.iter().map(|(p, s)| (p.as_str(), s.as_str())).collect();
        let g = index_sources(&files, &[]).unwrap();
        let mut got: Vec<&str> =
            g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).map(|e| e.to.trim_start_matches("endpoint:http:")).collect();
        got.sort();
        assert_eq!(got, want, "{lang}: {call} on {types:?}");
    };
    let feign = |rest: &str| format!("@FeignClient(name = \"cards\") {rest}");
    let plain = feign("interface CardClient extends CardApi {}");
    let get = "interface CardApi { @GetMapping(\"/{id}\") String get(String id); }";

    // A `@RequestMapping` without a path is not a prefix.
    let api = format!("@RequestMapping(produces = \"application/json\") {get}");
    let client = feign("@RequestMapping(\"/api\") interface CardClient extends CardApi { @GetMapping(\"/own\") String own(); }");
    check("java", &[("shop", &api), ("shop", &client)], "get(\"1\")", &["GET http://cards/api/{id}"]);
    check("java", &[("shop", &api), ("shop", &client)], "own()", &["GET http://cards/api/own"]);

    // The interface that is imported or written in full, not another of its name.
    let away = feign("interface CardClient extends com.lib.CardApi {}");
    check("java", &[("shop", get), ("shop", &away)], "get(\"1\")", &[]);
    let lib = format!("import com.lib.CardApi;\n{plain}");
    check("java", &[("billing", get), ("shop", &lib)], "get(\"1\")", &[]);
    check("java", &[("billing", get), ("shop", &plain)], "get(\"1\")", &[]);
    let star = format!("import billing.*;\n{plain}");
    check("java", &[("billing", get), ("shop", &star)], "get(\"1\")", &["GET http://cards/{id}"]);

    // One interface's prefix is not another's, and the nearest one counts.
    let prefixed = format!("@RequestMapping(\"/cards\") {get}");
    let health = "interface HealthApi { @GetMapping(\"/health\") String health(); }";
    let both = feign("interface CardClient extends CardApi, HealthApi {}");
    check("java", &[("shop", &prefixed), ("shop", health), ("shop", &both)], "health()", &["GET http://cards/health"]);
    check("java", &[("shop", &prefixed), ("shop", health), ("shop", &both)], "get(\"1\")", &["GET http://cards/cards/{id}"]);
    let base = "@RequestMapping(\"/base\") interface Base { @GetMapping(\"/b\") String b(); }";
    let middle = prefixed.replace("CardApi {", "CardApi extends Base {");
    check("java", &[("shop", base), ("shop", &middle), ("shop", &plain)], "get(\"1\")", &["GET http://cards/cards/{id}"]);
    check("java", &[("shop", base), ("shop", &middle), ("shop", &plain)], "b()", &["GET http://cards/base/b"]);

    // An override replaces a method however its types are written, whatever the
    // order of the interfaces. One without a mapping keeps the inherited one.
    let crud = "interface Crud<T> { @PostMapping(\"/old\") void save(T t, java.lang.String by); }";
    let client = feign("interface CardClient extends Crud<Card> { @PostMapping(\"/new\") void save(Card c, String by); }");
    check("java", &[("shop", crud), ("shop", &client)], "save(null, \"\")", &["POST http://cards/new"]);
    let client = client.replace("@PostMapping(\"/new\") ", "");
    check("java", &[("shop", crud), ("shop", &client)], "save(null, \"\")", &["POST http://cards/old"]);
    let narrow = "interface Narrow extends CardApi { @GetMapping(\"/narrow\") String get(String id); }";
    for order in ["CardApi, Narrow", "Narrow, CardApi"] {
        let client = feign(&format!("interface CardClient extends {order} {{}}"));
        check("java", &[("shop", get), ("shop", narrow), ("shop", &client)], "get(\"1\")", &["GET http://cards/narrow"]);
    }

    // Methods of one interface, or of two that are unrelated, do not replace each other.
    let dates = feign("interface CardClient { @GetMapping(\"/q\") String f(java.util.Date d); @GetMapping(\"/u\") String f(java.sql.Date d); }");
    check("java", &[("shop", &dates)], "f(null)", &["GET http://cards/q", "GET http://cards/u"]);
    let twice = "interface Crud<T> { @GetMapping(\"/s\") String f(String s); @GetMapping(\"/t\") String f(T t); }";
    let client = feign("interface CardClient extends Crud<Card> {}");
    check("java", &[("shop", twice), ("shop", &client)], "f(null)", &["GET http://cards/s", "GET http://cards/t"]);
    let array = "interface Crud<T> { @PostMapping(\"/old\") void f(T[] all); }";
    let client = feign("interface CardClient extends Crud<Card> { @PostMapping(\"/new\") void f(Card[] all); }");
    check("java", &[("shop", array), ("shop", &client)], "f(null)", &["POST http://cards/new"]);

    // A parent outside the workspace is still a second parent, and a prefix
    // reaches a shared interface whatever the order.
    let client = feign("@RequestMapping(\"/api\") interface CardClient extends CardApi, com.lib.Marker { @GetMapping(\"/own\") String own(); }");
    check("java", &[("shop", &prefixed), ("shop", &client)], "own()", &["GET http://cards/api/own"]);
    let ping = "interface Base { @GetMapping(\"/ping\") String ping(); }";
    let one = "interface One extends Base {}";
    let two = "@RequestMapping(\"/two\") interface Two extends Base {}";
    for order in ["One, Two", "Two, One"] {
        let client = feign(&format!("interface CardClient extends {order} {{}}"));
        check("java", &[("shop", ping), ("shop", one), ("shop", two), ("shop", &client)], "ping()", &["GET http://cards/two/ping"]);
    }

    // An interface inside a class is only meant by the class's name, or in it.
    let nested = "class Holder { interface CardApi { @GetMapping(\"/nested\") String get(String id); } }";
    let star = format!("import billing.*;\n{plain}");
    check("java", &[("shop", nested), ("billing", get), ("shop", &star)], "get(\"1\")", &["GET http://cards/{id}"]);
    check("java", &[("shop", nested), ("shop", &plain)], "get(\"1\")", &[]);
    let outer = plain.replace("extends CardApi", "extends Holder.CardApi");
    check("java", &[("shop", nested), ("shop", &outer)], "get(\"1\")", &["GET http://cards/nested"]);
    check("java", &[("shop", get), ("shop", &outer)], "get(\"1\")", &[]);
    let comment = format!("import billing.CardApi /* shared */;\n{plain}");
    check("java", &[("billing", get), ("shop", &get.replace("/{id}", "/wrong")), ("shop", &comment)], "get(\"1\")", &["GET http://cards/{id}"]);

    // Interfaces that extend each other, and a client path that is not known.
    let a = "interface CardApi extends Base { @GetMapping(\"/a\") String a(); }";
    let b = "interface Base extends CardApi { @GetMapping(\"/b\") String b(); }";
    check("java", &[("shop", a), ("shop", b), ("shop", &plain)], "b()", &["GET http://cards/b"]);
    let client = plain.replace("\"cards\"", "\"cards\", path = Paths.BASE");
    check("java", &[("shop", get), ("shop", &client)], "get(\"1\")", &["GET http://cards/{**}"]);

    let get = "interface CardApi { @GetMapping(\"/{id}\") fun get(id: String): String }";
    let plain = feign("interface CardClient : CardApi");
    let api = format!("@RequestMapping(produces = [\"application/json\"]) {get}");
    let client = feign("@RequestMapping(\"/api\") interface CardClient : CardApi");
    check("kt", &[("shop", &api), ("shop", &client)], "get(\"1\")", &["GET http://cards/api/{id}"]);
    let lib = format!("import com.lib.CardApi\n{plain}");
    check("kt", &[("billing", get), ("shop", &lib)], "get(\"1\")", &[]);
    let alias = "import billing.CardApi as Api\n@FeignClient(name = \"cards\") interface CardClient : Api";
    check("kt", &[("billing", get), ("shop", alias)], "get(\"1\")", &["GET http://cards/{id}"]);
    let other = get.replace("/{id}", "/other/{id}");
    let named = format!("import billing.CardApi\n{plain}");
    check("kt", &[("billing", get), ("orders", &other), ("shop", &named)], "get(\"1\")", &["GET http://cards/{id}"]);
    let crud = "interface Crud<T> { @PostMapping(\"/old\") fun save(t: T) }";
    let client = feign("interface CardClient : Crud<Card> { @PostMapping(\"/new\") override fun save(t: Card) }");
    check("kt", &[("shop", crud), ("shop", &client)], "save(Card())", &["POST http://cards/new"]);
    let client = plain.replace("\"cards\"", "\"cards\", path = BASE");
    check("kt", &[("shop", get), ("shop", &client)], "get(\"1\")", &["GET http://cards/{**}"]);

    let crud = "interface Crud<T> { @GetMapping(\"/old\") fun on(f: (T) -> Unit): String }";
    let client = feign("interface CardClient : Crud<Card> { @GetMapping(\"/new\") override fun on(f: (Card) -> Unit): String }");
    check("kt", &[("shop", crud), ("shop", &client)], "on { }", &["GET http://cards/new"]);
    let nested = "class Holder {\n interface CardApi {\n @GetMapping(\"/nested\") fun get(id: String): String\n }\n}";
    check("kt", &[("shop", nested), ("shop", &plain)], "get(\"1\")", &[]);
    let outer = plain.replace(": CardApi", ": Holder.CardApi");
    check("kt", &[("shop", nested), ("shop", &outer)], "get(\"1\")", &["GET http://cards/nested"]);

    // Default and named arguments, and any number of them.
    let client = feign(
        "interface CardClient { @GetMapping(\"/by-query\") fun search(q: String): String\n @GetMapping(\"/paged\") fun search(page: Int = 0, size: Int = 20): String\n @GetMapping(\"/ids\") fun search(a: Int, vararg ids: String): String }",
    );
    check("kt", &[("shop", &client)], "search(size = 5)", &["GET http://cards/paged"]);
    check("kt", &[("shop", &client)], "search()", &["GET http://cards/paged"]);
    check("kt", &[("shop", &client)], "search(\"a\")", &["GET http://cards/by-query"]);
    check("kt", &[("shop", &client)], "search(1, \"a\", \"b\")", &["GET http://cards/ids"]);
}

/// `http://localhost:8081` + an unknown path: the port still says which service
/// is called, and the path is unknown, not `/`.
#[test]
fn an_unknown_path_right_after_the_port_keeps_the_service() {
    let client = r#"
@Service
public class CartService {
    private RestTemplate restTemplate;
    @Value("${product.url}")
    private String url;
    public Product find(String path) { return restTemplate.getForObject(url + path, Product.class); }
}
"#;
    let requests = |routes: &str| {
        let controller = format!("@RestController\npublic class ProductController {{\n{routes}\n}}\n");
        let g = index_sources(
            &[
                ("cart/pom.xml", ""),
                ("cart/src/main/resources/application.yml", "server:\n  port: 8082\nproduct:\n  url: http://localhost:8081\n"),
                ("cart/src/main/java/CartService.java", client),
                ("product/pom.xml", ""),
                ("product/src/main/resources/application.yml", "server:\n  port: 8081\n"),
                ("product/src/main/java/ProductController.java", &controller),
            ],
            &[],
        )
        .unwrap();
        let e = g.edges.iter().find(|e| e.kind == marco_graph::EdgeKind::Requests).cloned().unwrap();
        (e.to, e.attrs["service"].clone(), e.provenance.confidence)
    };
    let home = "@GetMapping(\"/\") public String home() { return \"\"; }";
    let one = "@GetMapping(\"/{name}\") public Product one(@PathVariable String name) { return null; }";
    let (to, service, confidence) = requests(&format!("{home}\n{one}"));
    assert_eq!((to.as_str(), service, confidence), ("endpoint:http:GET /:name", json!("service:product"), Confidence::Medium));
    let (to, service, _) = requests(home);
    assert_eq!((to.as_str(), service), ("endpoint:http:GET {env:product.url}{path}", json!("service:product")));
}

#[test]
fn spring_clients_reach_services_through_spring_configuration() {
    let compose = r#"
services:
  orders:
    build: ./orders
    environment:
      PAYMENTS_URL: http://payments:8082
  payments:
    build: ./payments
  inventory:
    build: ./inventory
  users:
    build: ./users
"#;
    let orders_yml = r#"
spring:
  application:
    name: orders
clients:
  payments:
    url: ${PAYMENTS_URL:http://localhost:8082}
  inventory:
    base-url: http://inventory:8083
"#;
    let props = r#"
package shop.orders;

import org.springframework.boot.context.properties.ConfigurationProperties;

@ConfigurationProperties(prefix = "clients.inventory")
public class InventoryProperties {
    private String baseUrl;
    public String getBaseUrl() { return baseUrl; }
}
"#;
    let users_client = r#"
package shop.orders;

@FeignClient(name = "users-service")
public interface UsersClient {
    @GetMapping("/api/users/{id}")
    User find(@PathVariable("id") Long id);
}
"#;
    let service = r#"
package shop.orders;

@Service
public class OrderService {
    private static final String PAYMENTS = "/api/payments";
    private final RestTemplate restTemplate;
    private final WebClient inventory;
    private final UsersClient usersClient;

    @Value("${clients.payments.url}")
    private String paymentsUrl;

    public OrderService(RestTemplate restTemplate, WebClient.Builder builder, InventoryProperties props, UsersClient usersClient) {
        this.restTemplate = restTemplate;
        this.inventory = builder.baseUrl(props.getBaseUrl()).build();
        this.usersClient = usersClient;
    }

    public void place(Order order) {
        usersClient.find(order.getUserId());
        inventory.get().uri("/api/stock/{sku}", order.getSku()).retrieve().bodyToMono(Stock.class).block();
        restTemplate.postForObject(paymentsUrl + PAYMENTS, order, Payment.class);
    }
}
"#;
    let payments = r#"
package shop.payments;

@RestController
@RequestMapping("/api/payments")
public class PaymentController {
    @PostMapping
    public Payment pay(@RequestBody Order order) { return null; }
}
"#;
    let stock = |pkg: &str| {
        format!(
            "package shop.{pkg};\n\n@RestController\npublic class StockController {{\n    @GetMapping(\"/api/stock/{{sku}}\")\n    public Stock stock(@PathVariable String sku) {{ return null; }}\n}}\n"
        )
    };
    let (inventory, users_stock) = (stock("inventory"), stock("users"));
    let users = r#"
package shop.users;

@RestController
public class UserController {
    @GetMapping("/api/users/{id}")
    public User user(@PathVariable Long id) { return null; }
}
"#;
    let g = index_sources(
        &[
            ("docker-compose.yml", compose),
            ("orders/pom.xml", ""),
            ("orders/src/main/resources/application.yml", orders_yml),
            ("orders/src/main/java/shop/orders/InventoryProperties.java", props),
            ("orders/src/main/java/shop/orders/UsersClient.java", users_client),
            ("orders/src/main/java/shop/orders/OrderService.java", service),
            ("payments/pom.xml", ""),
            ("payments/src/main/java/shop/payments/PaymentController.java", payments),
            ("inventory/pom.xml", ""),
            ("inventory/src/main/java/shop/inventory/StockController.java", &inventory),
            ("users/pom.xml", ""),
            ("users/src/main/resources/application.properties", "spring.application.name=users-service\n"),
            ("users/src/main/java/shop/users/UserController.java", users),
            ("users/src/main/java/shop/users/StockController.java", &users_stock),
        ],
        &[],
    )
    .unwrap();
    let requests: Vec<(&str, &str, &serde_json::Value)> = g
        .edges
        .iter()
        .filter(|e| e.kind == marco_graph::EdgeKind::Requests && e.from.ends_with("OrderService.place"))
        .map(|e| (e.attrs["via"].as_str().unwrap_or(""), e.to.as_str(), e.attrs.get("service").unwrap_or(&serde_json::Value::Null)))
        .collect();
    assert_eq!(
        requests,
        [
            ("feign", "endpoint:http:users:GET /api/users/:id", &json!("service:users")),
            ("webclient", "endpoint:http:inventory:GET /api/stock/:sku", &json!("service:inventory")),
            ("resttemplate", "endpoint:http:payments:POST /api/payments", &json!("service:payments")),
        ],
        "{:#?}",
        g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).collect::<Vec<_>>()
    );
    // The RestTemplate URL went through the property and the variable that overrides its default.
    let pay = g.edges.iter().find(|e| e.attrs.get("via") == Some(&json!("resttemplate"))).unwrap();
    let vars: Vec<&str> = pay.attrs["config"].as_array().unwrap().iter().filter_map(|c| c["variable"].as_str()).collect();
    assert_eq!(vars, ["clients.payments.url", "PAYMENTS_URL"]);
}

#[test]
fn java_client_urls_are_read_without_running_code() {
    let code = r#"
package shop;

@FeignClient(name = "billing", url = "${billing.url:http://localhost:9000}", path = "/v1")
@RequestMapping("/invoices")
interface BillingClient {
    @RequestMapping(method = RequestMethod.POST, value = "/{id}/send")
    void send(@PathVariable("id") String id);
}

public class Clients {
    private final Environment env;
    private final RestClient rest = RestClient.create(System.getenv("RATES_URL"));
    private final BillingClient billing;

    public Clients(@Value("${search.url}") String search, Environment env, BillingClient billing) {
        this.env = env;
        this.billing = billing;
        HttpRequest.newBuilder().uri(URI.create(search + "/q")).POST(BodyPublishers.noBody()).build();
    }

    void all(String id, WebClient web) throws Exception {
        String base = env.getProperty("audit.url", "http://audit:8080");
        HttpRequest.newBuilder(URI.create(String.format("%s/events/%s", base, id))).DELETE().build();
        rest.method(HttpMethod.PUT).uri(uriBuilder -> uriBuilder.path("/rates").path("/{code}").build(id)).retrieve();
        String url = UriComponentsBuilder.fromHttpUrl(base).path("/search").queryParam("q", id).toUriString();
        new RestTemplate().exchange(url, HttpMethod.GET, null, String.class);
        web.post().uri("/" + id).retrieve();
        billing.send(id);
    }

    RouteLocator routes(RouteLocatorBuilder builder) {
        return builder.routes().route(r -> r.path("/orders/**").and().method("POST").uri(System.getenv("ORDERS_URL"))).build();
    }
}
"#;
    let g = index_sources(&[("app/src/main/java/shop/Clients.java", code)], &[]).unwrap();
    let mut calls: Vec<(String, &str)> = g
        .edges
        .iter()
        .filter(|e| e.kind == marco_graph::EdgeKind::Requests)
        .map(|e| (e.to.trim_start_matches("endpoint:http:").to_string(), e.attrs["via"].as_str().unwrap_or("")))
        .collect();
    calls.sort();
    let want: Vec<(String, &str)> = [
        ("DELETE {env:audit.url=http://audit:8080}/events/{id}", "java-http"),
        ("GET {env:audit.url=http://audit:8080}/search", "resttemplate"),
        ("POST {?}/{id}", "webclient"),
        ("POST {env:ORDERS_URL}/orders/{**}", "gateway"),
        ("POST {env:billing.url=http://localhost:9000}/v1/invoices/{id}/send", "feign"),
        ("POST {env:search.url}/q", "java-http"),
        ("PUT {env:RATES_URL}/rates/{code}", "restclient"),
    ]
    .iter()
    .map(|(u, v)| (u.to_string(), *v))
    .collect();
    assert_eq!(calls, want);
}

#[test]
fn elide_models_serve_the_routes_clients_call() {
    let model = |marks: &str, class: &str, body: &str| {
        format!(
            "package shop.models;\nimport com.yahoo.elide.annotation.*;\nimport jakarta.persistence.*;\n{marks}\npublic class {class} {{\n@Id private UUID id;\n{body}\n}}\n"
        )
    };
    let store = model(
        "@Include\n@Entity(name = \"book_store\")",
        "BookStore extends Base",
        "@OneToMany(mappedBy = \"store\") private List<shop.models.Shelf> shelves;\n@Exclude @OneToMany private List<Shelf> hidden;\n@OneToMany private List<Audit> audits;",
    );
    let base = "package shop.models;\n@MappedSuperclass\npublic abstract class Base {\n@ManyToOne public Person getOwner() { return owner; }\n}\n";
    let shelf = model("@Include(rootLevel = false)", "Shelf", "@ManyToOne private BookStore store;");
    let person = model("@Include(name = \"people\")", "Person", "private String name;");
    let audit = model("@Entity", "Audit", "");
    let on = "elide.json-api.path=/api/v1\nelide.json-api.enabled=true\nelide.graphql.path=/graphql\nelide.graphql.enabled=false\n";
    let client = r#"
import axios from "axios";
const api = axios.create({ baseURL: window.env.API_URL });
export const deep = (s, id) => api.get(`/book_store/${s}/shelves/${id}/store?include=owner`);
export const add = (s) => api.post(`book_store/${s}/shelves`, {});
export const owner = (s) => api.patch(`/book_store/${s}/relationships/owner`, {});
export const full = (s) => fetch(`/api/v1/book_store/${s}/owner`);
export const bulk = () => api.post("/operations", {});
export const people = () => api.get("/people");
export const hidden = (s) => api.get(`/book_store/${s}/hidden`);
export const audits = (s) => api.get(`/book_store/${s}/audits`);
export const notRoot = (id) => api.get(`/shelf/${id}`);
export const wrongVerb = (s) => api.put(`/book_store/${s}`, {});
export const word = () => api.get("/book_store/search/shelves");
export const bare = (s) => fetch(`/book_store/${s}/owner`);
export const other = (s) => fetch(`https://api.example.com/api/v1/book_store/${s}/shelves`);
export const cdn = (s) => fetch(`//cdn.example.com/api/v1/book_store/${s}/shelves`);
"#;
    let run = |settings: &str| {
        let files = [
            ("api/src/main/java/shop/models/BookStore.java", store.as_str()),
            ("api/src/main/java/shop/models/Base.java", base),
            ("api/src/main/java/shop/models/Shelf.java", shelf.as_str()),
            ("api/src/main/java/shop/models/Person.java", person.as_str()),
            ("api/src/main/java/shop/models/Audit.java", audit.as_str()),
            ("api/src/main/resources/application.properties", settings),
            ("ui/src/client.ts", client),
        ];
        let g = crate::index_sources(&files, &["axios"]).unwrap();
        let routes: Vec<String> =
            g.nodes.iter().filter(|n| n.attrs.get("framework").is_some_and(|f| f == "elide")).map(|n| n.name.replace("/api/v1/", "~/")).collect();
        let mut links: Vec<(String, String)> = g
            .edges
            .iter()
            .filter(|e| e.kind == marco_graph::EdgeKind::Requests)
            .map(|e| {
                let to = g.nodes.iter().find(|n| n.id == e.to).unwrap();
                let to = if to.attrs.contains_key("url") { "-".to_string() } else { to.name.replace("/api/v1/", "~/") };
                (e.from.rsplit(':').next().unwrap().to_string(), to)
            })
            .collect();
        links.sort();
        (routes, links)
    };
    let (routes, links) = run(on);
    let root = |name: &str| {
        let one = format!("~/{name}/:{name}Id");
        [format!("DELETE {one}"), format!("GET {one}"), format!("GET ~/{name}"), format!("PATCH {one}"), format!("POST ~/{name}")]
    };
    let mut want: Vec<String> = root("book_store").into_iter().chain(root("people")).collect();
    want.extend(
        [
            "GET ~/book_store/:book_storeId/owner",
            "GET ~/book_store/:book_storeId/shelves/:shelfId/store",
            "PATCH ~/book_store/:book_storeId/relationships/owner",
            "POST ~/book_store/:book_storeId/shelves",
            "POST ~/operations",
        ]
        .map(String::from),
    );
    want.sort();
    let mut routes = routes;
    routes.sort();
    assert_eq!(routes, want);
    let want = [
        ("add", "POST ~/book_store/:book_storeId/shelves"),
        ("audits", "-"),
        // A path from the root is the whole path: the API's own part is missing.
        ("bare", "-"),
        ("bulk", "POST ~/operations"),
        ("cdn", "-"),
        ("deep", "GET ~/book_store/:book_storeId/shelves/:shelfId/store"),
        ("full", "GET ~/book_store/:book_storeId/owner"),
        ("hidden", "-"),
        ("notRoot", "-"),
        ("other", "-"),
        ("owner", "PATCH ~/book_store/:book_storeId/relationships/owner"),
        ("people", "GET ~/people"),
        ("word", "-"),
        ("wrongVerb", "-"),
    ];
    assert_eq!(links, want.map(|(a, b)| (a.to_string(), b.to_string())));
    // Not turned on, or at a path that is not known.
    assert!(run("elide.json-api.path=/api/v1\n").0.is_empty());
    assert!(run("elide.json-api.path=${API_PATH}\nelide.json-api.enabled=true\n").0.is_empty());
}

#[test]
fn elide_versions_packages_and_java_clients() {
    let model = |package: &str, marks: &str, class: &str, body: &str| {
        format!(
            "package {package};\nimport com.yahoo.elide.annotation.*;\nimport javax.persistence.*;\n{marks}\npublic class {class} {{\n{body}\n}}\n"
        )
    };
    let on = "elide.json-api.path=/api/v1\nelide.json-api.enabled=true\n";
    let client = r#"
package shop.orders;

@FeignClient(name = "books", url = "${books.url}")
interface BookClient {
    @GetMapping("/api/v1/book/{id}/pages")
    List<Page> pages(@PathVariable("id") String id);
}
@Service
class Reader {
    private final BookClient books;
    Reader(BookClient books) { this.books = books; }
    public void read(String id) { books.pages(id); }
}
"#;
    let run = |page: &str, more: &[(&str, &str)]| {
        let book = model("shop.books", "@Include", "Book", "@OneToMany private List<Page> pages;");
        let page = model("shop.books", page, "Page", "");
        let mut files = vec![
            ("api/src/main/java/shop/books/Book.java", book.as_str()),
            ("api/src/main/java/shop/books/Page.java", page.as_str()),
            ("api/src/main/resources/application.properties", on),
            ("orders/src/main/java/shop/orders/Reader.java", client),
        ];
        files.extend(more);
        let g = crate::index_sources(&files, &[]).unwrap();
        let served = g.nodes.iter().filter(|n| n.attrs.get("framework").is_some_and(|f| f == "elide"));
        let routes: Vec<String> = served.filter(|n| n.name.starts_with("GET")).map(|n| n.name.clone()).collect();
        let linked = g.edges.iter().any(|e| e.kind == marco_graph::EdgeKind::Requests && e.to.ends_with("/book/:bookId/pages"));
        (routes, linked)
    };
    let (all, one, nested) = ("GET /api/v1/book", "GET /api/v1/book/:bookId", "GET /api/v1/book/:bookId/pages");
    // A model is a root by default, and a Feign client's call counts.
    let (routes, linked) = run("@Include(rootLevel = false)", &[]);
    assert_eq!((routes, linked), (vec![all.into(), one.into(), nested.into()], true));
    // Elide 4: only the models that say so.
    let (routes, linked) = run("@Include(rootLevel = true)", &[]);
    assert_eq!((routes, linked), (vec!["GET /api/v1/page".into(), "GET /api/v1/page/:pageId".into()], false));
    // A model of another version is not served with the others.
    let (routes, linked) = run("@Include(rootLevel = false)\n@ApiVersion(version = \"2\")", &[]);
    assert_eq!((routes, linked), (vec![all.into(), one.into()], false));
    // The package gives its models a prefix (`shop_book`).
    let prefix = "@Include(name = \"shop\")\npackage shop.books;\nimport com.yahoo.elide.annotation.Include;\n";
    assert!(run("@Include", &[("api/src/main/java/shop/books/package-info.java", prefix)]).0.is_empty());
}

#[test]
fn a_java_client_does_not_replace_the_route_it_calls() {
    let code = r#"
package shop;

@RestController
class Items {
    private final WebClient client = WebClient.builder().baseUrl("/api").build();

    @GetMapping("/api/items")
    public List<Item> items() { return null; }

    @Scheduled(cron = "0 0 * * * *")
    public void sync() { client.get().uri("/items").retrieve(); }
}
"#;
    let g = crate::index_sources(&[("api/src/main/java/shop/Items.java", code)], &[]).unwrap();
    let route = g.nodes.iter().find(|n| n.id == "endpoint:http:GET /api/items").unwrap();
    assert_eq!(route.attrs["framework"], "spring");
}

#[test]
fn java_rest_repositories_zuul_routes_and_url_helpers() {
    let items = r#"
package shop.items;

@RepositoryRestResource(path = "items", collectionResourceRel = "items")
public interface ItemRepository extends CrudRepository<Item, Long> {
    Item findByCode(@Param("code") String code);

    @RestResource(path = "named")
    List<Item> findByName(@Param("name") String name);

    @RestResource(exported = false)
    Item findBySecret(String secret);

    @Override
    @RestResource(exported = false)
    void deleteById(Long id);
}
"#;
    let hidden = "package shop.items;\n@RepositoryRestResource(exported = false, path = \"hidden\")\npublic interface HiddenRepository extends CrudRepository<Hidden, Long> {}\n";
    let paging = |package: &str| {
        format!(
            "package {package};\n@RepositoryRestResource(path = \"old\")\npublic interface R extends PagingAndSortingRepository<Old, Long> {{}}\n"
        )
    };
    let unnamed = "package shop.items;\n@RepositoryRestResource\npublic interface PersonRepository extends CrudRepository<Person, Long> {}\n";
    let client = r#"
package shop.orders;

@Component
public class ItemClient {
    private RestTemplate restTemplate;
    private OAuth2RestOperations secured;
    private String host;
    private long port;
    private String url = "http://items";

    public ItemClient(@Value("${item.host:items}") String host, @Value("${item.port:8080}") long port) {
        this.host = host;
        this.port = port;
    }

    private String itemsUrl() {
        String url;
        if (ribbon) {
            ServiceInstance instance = loadBalancer.choose("ITEMS");
            url = String.format("http://%s:%s/items/", instance.getHost(), instance.getPort());
        } else {
            url = String.format("http://%s:%s/items/", host, port);
        }
        return url;
    }

    private String eitherUrl() {
        String url;
        if (ribbon) { url = "http://items/items"; } else { url = "http://other/items"; }
        return url;
    }

    public Item one(long id) {
        return restTemplate.getForObject(itemsUrl() + id, Item.class);
    }

    public Item byCode(String code) {
        return secured.getForObject("http://items/items/search/findByCode?code={code}", Item.class, code);
    }

    private String under(String path) {
        return "http://items/" + path;
    }

    private String base() { return "http://items"; }
    private String all() { return base() + "/items"; }
    private String single(Object id) { return all() + "/" + id; }

    public Item chained(Order o) {
        return restTemplate.getForObject(single(/* its item */ o.getItemId()), Item.class);
    }

    public Item sameName(Order o) {
        String url;
        url = this.url + "/items";
        return restTemplate.getForObject(url, Item.class);
    }

    private String oneOf(boolean b) {
        if (b) return "http://a/items";
        return "http://b/items";
    }

    public Item filled(long id) {
        return restTemplate.getForObject(under("items/" + id), Item.class);
    }

    public Item twoReturns() {
        return restTemplate.getForObject(oneOf(true), Item.class);
    }

    public Item built() {
        String s;
        s = "http://items";
        s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a";
        s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a";
        s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a"; s = s + "/a";
        return restTemplate.getForObject(s, Item.class);
    }

    public Item either() {
        return restTemplate.getForObject(eitherUrl(), Item.class);
    }
}
"#;
    let compose =
        "services:\n  gateway:\n    build: ./gateway\n  config:\n    build: ./config\n  items:\n    build: ./items\n  orders:\n    build: ./orders\n";
    let graph = index_sources(
        &[
            ("docker-compose.yml", compose),
            ("items/src/main/java/shop/items/ItemRepository.java", items),
            ("items/src/main/java/shop/items/HiddenRepository.java", hidden),
            ("old/src/main/java/shop/old/OldRepository.java", &paging("shop.old")),
            ("old/src/main/java/shop/old/Old.java", "package shop.old;\nimport javax.persistence.Entity;\n@Entity\npublic class Old {}\n"),
            ("fresh/src/main/java/shop/fresh/FreshRepository.java", &paging("shop.fresh")),
            ("items/src/main/java/shop/items/PersonRepository.java", unnamed),
            ("orders/src/main/java/shop/orders/ItemClient.java", client),
            ("config/src/main/resources/application.yml", "spring.cloud.config.server.native.search-locations: classpath:/shared\n"),
            ("config/src/main/resources/shared/gateway.yml", "zuul:\n  routes:\n    items:\n      path: /shop/**\n      serviceId: ITEMS\n"),
        ],
        &[],
    )
    .unwrap();
    let mut routes: Vec<&str> =
        graph.nodes.iter().filter(|n| n.attrs.contains_key("path")).map(|n| n.id.trim_start_matches("endpoint:http:")).collect();
    routes.sort();
    assert_eq!(
        routes,
        [
            "fresh:GET /old",
            "gateway:* /shop/:rest*",
            "items:GET /items",
            "items:GET /items/:id",
            "items:GET /items/search/findByCode",
            "items:GET /items/search/named",
            "items:PATCH /items/:id",
            "items:POST /items",
            "items:PUT /items/:id",
            "old:DELETE /old/:id",
            "old:GET /old",
            "old:GET /old/:id",
            "old:PATCH /old/:id",
            "old:POST /old",
            "old:PUT /old/:id",
        ]
    );
    let to = |from: &str| graph.edges.iter().find(|e| e.kind == marco_graph::EdgeKind::Requests && e.from.ends_with(from)).unwrap();
    assert_eq!(to("ItemClient.one").to, "endpoint:http:items:GET /items/:id");
    assert_eq!(to("ItemClient.byCode").to, "endpoint:http:items:GET /items/search/findByCode");
    // The helper's parameter takes the argument.
    assert_eq!(to("ItemClient.filled").to, "endpoint:http:items:GET /items/:id");
    // Helpers that call helpers; an argument that is not known leaves the parameter.
    assert_eq!(to("ItemClient.chained").to, "endpoint:http:items:GET /items/:id");
    assert_eq!(to("ItemClient.sameName").to, "endpoint:http:items:GET /items");
    // Two known URLs, one per branch: neither is picked.
    assert_eq!(to("ItemClient.either").to, "endpoint:http:GET {url}");
    assert_eq!(to("ItemClient.twoReturns").to, "endpoint:http:GET {?}");
    // Built up in steps: unknown, and found out quickly.
    assert_eq!(to("ItemClient.built").to, "endpoint:http:GET {s}");
    // The gateway serves the route its config server hands it, and forwards to the service.
    let route = to("gateway:* /shop/:rest*");
    assert_eq!(route.attrs["service"], "service:items");
    assert!(graph.edges.iter().any(|e| e.from == "service:gateway" && e.to == "endpoint:http:gateway:* /shop/:rest*"));
    let zuul = graph.nodes.iter().find(|n| n.id == "endpoint:http:gateway:* /shop/:rest*").unwrap();
    assert_eq!(zuul.attrs["framework"], "zuul");
}

#[test]
fn java_beans_retrofit_okhttp_and_gateway_routes() {
    let compose = r#"
services:
  gateway:
    build: ./gateway
  orders:
    build: ./orders
  users:
    build: ./users
"#;
    let gateway_yml = r#"
spring:
  cloud:
    gateway:
      routes:
        - id: users
          uri: lb://users
          predicates:
            - Path=/api/users/{id}
            - Method=GET
          filters:
            - StripPrefix=1
"#;
    let gateway = r#"
package shop.gateway;

@Configuration
public class Routes {
    @Bean
    public RouteLocator routes(RouteLocatorBuilder builder) {
        return builder.routes()
            .route("orders", r -> r.path("/api/orders/**").filters(f -> f.stripPrefix(1)).uri("http://orders:8080"))
            .build();
    }
}
"#;
    let config = r#"
package shop.orders;

@Configuration
public class Clients {
    @Bean
    public WebClient usersClient(WebClient.Builder builder, @Value("${users.url:http://users:8080}") String url) {
        return builder.baseUrl(url).build();
    }

    @Bean
    public RestTemplate usersTemplate(RestTemplateBuilder builder) {
        return builder.rootUri("http://users:8080").build();
    }

    @Bean
    public RestTemplate otherTemplate(RestTemplateBuilder builder) {
        return builder.rootUri("http://elsewhere").build();
    }

    @Bean
    public UsersApi usersApi() {
        Retrofit retrofit = new Retrofit.Builder().baseUrl("http://users:8080/").build();
        return retrofit.create(UsersApi.class);
    }
}
"#;
    let api = r#"
package shop.orders;

public interface UsersApi {
    @GET("users/{id}")
    Call<User> user(@Path("id") long id);
}
"#;
    let service = r#"
package shop.orders;

@Service
@RequiredArgsConstructor
public class OrderService {
    private final WebClient users;
    @Qualifier("usersTemplate")
    private final RestTemplate template;
    private final UsersApi usersApi;
    private final OkHttpClient http;

    public void check(long id) throws Exception {
        users.get().uri("/users/{id}", id).retrieve();
        template.getForObject("/users/{id}", User.class, id);
        usersApi.user(id);
        HttpUrl url = HttpUrl.parse("http://users:8080").newBuilder().addPathSegment("users").addPathSegment(String.valueOf(id)).build();
        http.newCall(new Request.Builder().url(url).get().build()).execute();
    }
}
"#;
    let orders = r#"
package shop.orders;

@RestController
public class OrderController {
    @GetMapping("/orders/{id}")
    public Order get(@PathVariable long id) { return null; }
}
"#;
    let users = r#"
package shop.users;

@RestController
public class UserController {
    @GetMapping("/users/{id}")
    public User get(@PathVariable long id) { return null; }
}
"#;
    let g = index_sources(
        &[
            ("docker-compose.yml", compose),
            ("gateway/pom.xml", ""),
            ("gateway/src/main/resources/application.yml", gateway_yml),
            ("gateway/src/main/java/shop/gateway/Routes.java", gateway),
            ("orders/pom.xml", ""),
            ("orders/src/main/java/shop/orders/Clients.java", config),
            ("orders/src/main/java/shop/orders/UsersApi.java", api),
            ("orders/src/main/java/shop/orders/OrderService.java", service),
            ("orders/src/main/java/shop/orders/OrderController.java", orders),
            ("users/pom.xml", ""),
            ("users/src/main/resources/application.properties", "spring.application.name=users\n"),
            ("users/src/main/java/shop/users/UserController.java", users),
        ],
        &[],
    )
    .unwrap();
    let requests = |from: &str| -> Vec<(String, String, Option<String>)> {
        let mut out: Vec<_> = g
            .edges
            .iter()
            .filter(|e| e.kind == marco_graph::EdgeKind::Requests && e.from.contains(from))
            .map(|e| {
                (e.attrs["via"].as_str().unwrap_or("").to_string(), e.to.clone(), e.attrs.get("service").and_then(|s| s.as_str()).map(String::from))
            })
            .collect();
        out.sort();
        out
    };
    let user = "endpoint:http:users:GET /users/:id".to_string();
    let svc = Some("service:users".to_string());
    assert_eq!(
        requests("OrderService.check"),
        [
            ("okhttp".into(), user.clone(), svc.clone()),
            ("resttemplate".into(), user.clone(), svc.clone()),
            ("retrofit".into(), user.clone(), svc.clone()),
            ("webclient".into(), user.clone(), svc.clone()),
        ]
    );
    // The gateway's routes are its own endpoints, and forward to the service behind them.
    let forwards = requests("endpoint:http:gateway:");
    assert_eq!(
        forwards,
        [
            ("gateway".into(), "endpoint:http:* http://orders:8080/orders/{**}".into(), Some("service:orders".into())),
            ("gateway".into(), user.clone(), svc.clone()),
        ],
        "{forwards:#?}"
    );
    let routes: Vec<&str> =
        g.nodes.iter().filter(|n| n.attrs.get("framework") == Some(&json!("spring-cloud-gateway"))).map(|n| n.id.as_str()).collect();
    assert_eq!(routes, ["endpoint:http:gateway:* /api/orders/:rest*", "endpoint:http:gateway:GET /api/users/:id"]);
}

#[test]
fn configuration_properties_bound_by_a_bean_method() {
    let code = r#"
package shop;

public class OrdersProps {
    private String url;
    public String getUrl() { return url; }
}

@Configuration
class Config {
    @Bean
    @ConfigurationProperties(prefix = "clients.orders")
    public OrdersProps ordersProps() { return new OrdersProps(); }
}

public class Client {
    private final OrdersProps props;
    private final RestTemplate rest;

    void load() {
        rest.getForObject(props.getUrl() + "/orders", String.class);
    }
}
"#;
    let g = index_sources(&[("app/src/main/java/shop/Client.java", code)], &[]).unwrap();
    let calls: Vec<&str> = g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).map(|e| e.to.as_str()).collect();
    assert_eq!(calls, ["endpoint:http:GET {env:clients.orders.url}/orders"]);
}

#[test]
fn kotlin_clients_and_routes_link_across_services() {
    let compose = r#"
services:
  orders:
    build: ./orders
    environment:
      USERS_URL: http://users:8080
  users:
    build: ./users
  stock:
    build: ./stock
"#;
    let orders = r#"
package shop.orders

@ConfigurationProperties("clients.stock")
data class StockProps(val baseUrl: String)

@FeignClient(name = "users")
interface UsersClient {
    @GetMapping("/users/{id}")
    fun find(@PathVariable("id") id: Long): User
}

interface StockApi {
    @GET("stock/{sku}")
    suspend fun stock(@Path("sku") sku: String): Stock
}

@Configuration
class Clients {
    @Bean
    fun stockApi(props: StockProps): StockApi = Retrofit.Builder().baseUrl(props.baseUrl).build().create(StockApi::class.java)
}

@Service
class OrderService(
    private val rest: RestTemplate,
    private val users: UsersClient,
    private val stock: StockApi,
    @Value("\${users.url}") private val usersUrl: String,
) {
    private val ktor = HttpClient(CIO) { defaultRequest { url("http://stock:9000") } }
    private val web = WebClient.create(usersUrl)

    suspend fun place(id: Long, sku: String) {
        rest.getForObject("$usersUrl/users/$id", User::class.java)
        users.find(id)
        stock.stock(sku)
        ktor.get("/stock/$sku")
        web.get().uri("/users/{id}", id).retrieve()
        val request = Request.Builder().url("${usersUrl}/users/${id}").get().build()
    }
}
"#;
    let users = r#"
package shop.users

@RestController
@RequestMapping("/users")
class UserController {
    @GetMapping("/{id}")
    fun get(@PathVariable id: Long): User? = null
}
"#;
    let stock = r#"
package shop.stock

fun Application.module() {
    routing {
        route("/stock") {
            get("/{sku}") { call.respond("ok") }
        }
    }
}
"#;
    let g = index_sources(
        &[
            ("docker-compose.yml", compose),
            ("orders/build.gradle.kts", ""),
            (
                "orders/src/main/resources/application.yml",
                "users:\n  url: ${USERS_URL:http://localhost:8080}\nclients:\n  stock:\n    base-url: http://stock:9000/\n",
            ),
            ("orders/src/main/kotlin/shop/orders/Orders.kt", orders),
            ("users/build.gradle.kts", ""),
            ("users/src/main/kotlin/shop/users/UserController.kt", users),
            ("stock/build.gradle.kts", ""),
            ("stock/src/main/kotlin/shop/stock/Routes.kt", stock),
        ],
        &[],
    )
    .unwrap();
    let mut requests: Vec<(String, String)> = g
        .edges
        .iter()
        .filter(|e| e.kind == marco_graph::EdgeKind::Requests && e.from.ends_with("OrderService.place"))
        .map(|e| (e.attrs["via"].as_str().unwrap_or("").to_string(), e.to.clone()))
        .collect();
    requests.sort();
    let (user, stock) = ("endpoint:http:users:GET /users/:id".to_string(), "endpoint:http:stock:GET /stock/:sku".to_string());
    assert_eq!(
        requests,
        [
            ("feign".to_string(), user.clone()),
            ("ktor".into(), stock.clone()),
            ("okhttp".into(), user.clone()),
            ("resttemplate".into(), user.clone()),
            ("retrofit".into(), stock.clone()),
            ("webclient".into(), user.clone()),
        ],
        "{:#?}",
        g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).map(|e| (&e.to, &e.attrs)).collect::<Vec<_>>()
    );
}

#[test]
fn ktor_routes_in_route_extension_functions_take_their_callers_prefixes() {
    let app = r#"
package conf

fun Application.module() {
    routing {
        get("/healthz") { call.respond("ok") }
        route("/{year}") { yearRoutes() }
        route("/v2") { userRoutes() }
    }
}

private fun Route.yearRoutes() {
    userRoutes()
    route("/votes") { get { call.respond("ok") } }
}

fun Route.userRoutes() {
    post("sign") { call.respond("ok") }
}

fun Route.orphanRoutes() {
    get("/orphan/list") { call.respond("ok") }
}

class Images(private val client: HttpClient, private val imagesUrl: String) {
    suspend fun fetch(imageId: String) = client.get("$imagesUrl/$imageId")
}
"#;
    let g = index_sources(&[("build.gradle.kts", ""), ("src/main/kotlin/conf/App.kt", app)], &[]).unwrap();
    let mut routes: Vec<&str> = g.nodes.iter().filter(|n| n.id.starts_with("endpoint:http:") && !n.id.contains('{')).map(|n| n.id.as_str()).collect();
    routes.sort();
    assert_eq!(
        routes,
        [
            "endpoint:http:GET /:year/votes",
            "endpoint:http:GET /healthz",
            "endpoint:http:GET /orphan/list",
            "endpoint:http:POST /:year/sign",
            "endpoint:http:POST /v2/sign",
        ]
    );
    // Only unknowns where `/healthz` has a literal: not a call to it.
    assert!(
        !g.edges.iter().any(|e| e.kind == marco_graph::EdgeKind::Requests && e.to == "endpoint:http:GET /healthz"),
        "{:#?}",
        g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).collect::<Vec<_>>()
    );
}

#[test]
fn python_messaging_links_producers_to_consumers_across_services() {
    let compose = r#"
services:
  orders:
    build: ./orders
    environment:
      JOBS_QUEUE_URL: https://sqs.eu-west-1.amazonaws.com/123/jobs
  shipping:
    build: ./shipping
    environment:
      ORDERS_TOPIC: order-events
  worker:
    build: ./worker
    environment:
      QUEUE_URL: https://sqs.eu-west-1.amazonaws.com/123/jobs
"#;
    let settings = r#"
from pydantic_settings import BaseSettings

class Settings(BaseSettings):
    orders_topic: str = "order-events"

settings = Settings()
"#;
    let bus = r#"
from aiokafka import AIOKafkaProducer

class Bus:
    def __init__(self):
        self.producer = AIOKafkaProducer(bootstrap_servers="kafka:9092")

    async def publish(self, topic: str, payload: dict):
        await self.producer.send_and_wait(topic, payload)

    async def notify(self, websocket, text):
        await websocket.send(text)

bus = Bus()
"#;
    let service = r#"
import boto3
import redis
from .bus import bus
from .settings import settings

sqs = boto3.client("sqs")
r = redis.Redis()

async def place(order):
    await bus.publish(settings.orders_topic, {"id": order.id})
    r.xadd("audit", {"order": order.id})
    r.publish("cache-invalidate", order.id)
    url = sqs.get_queue_url(QueueName="jobs")["QueueUrl"]
    sqs.send_message(QueueUrl=url, MessageBody="x")
"#;
    let consumer = r#"
import os
from aiokafka import AIOKafkaConsumer

class OrderEvents:
    def __init__(self):
        self.consumer = AIOKafkaConsumer(os.environ["ORDERS_TOPIC"], bootstrap_servers="kafka:9092")

    async def run(self):
        async for msg in self.consumer:
            print(msg)
"#;
    let audit = r#"
import redis

r = redis.Redis()

def read_audit():
    r.xreadgroup("g", "c", {"audit": ">"})

def listen():
    p = r.pubsub()
    p.subscribe("cache-invalidate")
"#;
    let worker = r#"
import os
import boto3

sqs = boto3.resource("sqs")

def drain():
    queue = sqs.Queue(os.getenv("QUEUE_URL"))
    for m in queue.receive_messages():
        m.delete()
"#;
    let g = index_sources(
        &[
            ("docker-compose.yml", compose),
            ("orders/app/settings.py", settings),
            ("orders/app/bus.py", bus),
            ("orders/app/service.py", service),
            ("orders/app/handlers.py", "def shipped(event, publish):\n    publish(\"order-shipped\", event)\n"),
            ("shipping/events.py", consumer),
            ("shipping/audit.py", audit),
            ("worker/jobs.py", worker),
        ],
        &[],
    )
    .unwrap();
    let all = edges(&g, marco_graph::EdgeKind::Requests);
    let request = |to: &str| {
        g.edges.iter().find(|e| e.kind == marco_graph::EdgeKind::Requests && e.to == to).unwrap_or_else(|| panic!("nothing requests {to}: {all:#?}"))
    };
    let serves = |from: &str, to: &str| g.edges.iter().any(|e| e.kind == marco_graph::EdgeKind::Serves && e.from == from && e.to == to);
    // A Kafka topic named by a settings field (whose default the compose file does
    // not override for orders) and passed through a wrapper; the consumer's own
    // service sets it through the environment.
    let kafka = request("endpoint:topic:order-events");
    assert_eq!(kafka.from, "fn:orders/app/service.py:place");
    assert_eq!(kafka.provenance.confidence, Confidence::Medium, "{kafka:?}");
    assert!(serves("endpoint:topic:order-events", "fn:shipping/events.py:OrderEvents.run"), "a consumer made in __init__ is read in run");
    let consumed = g.edges.iter().find(|e| e.kind == marco_graph::EdgeKind::Serves && e.from == "endpoint:topic:order-events").unwrap();
    assert_eq!(consumed.attrs["config"][0]["variable"], json!("ORDERS_TOPIC"));
    // Redis streams and pub/sub keep their own names.
    assert_eq!(request("endpoint:topic:redis-stream:audit").from, "fn:orders/app/service.py:place");
    assert!(serves("endpoint:topic:redis-stream:audit", "fn:shipping/audit.py:read_audit"));
    assert_eq!(request("endpoint:topic:redis-channel:cache-invalidate").from, "fn:orders/app/service.py:place");
    assert!(serves("endpoint:topic:redis-channel:cache-invalidate", "fn:shipping/audit.py:listen"));
    // An SQS queue by name on one side and by URL from the environment on the other.
    assert_eq!(request("endpoint:topic:jobs").provenance.confidence, Confidence::High);
    assert!(serves("endpoint:topic:jobs", "fn:worker/jobs.py:drain"), "{:#?}", edges(&g, marco_graph::EdgeKind::Serves));
    // A sender handed in as a parameter of its name: the bound `bus.publish`.
    let injected = request("endpoint:topic:order-shipped");
    assert_eq!((injected.from.as_str(), injected.provenance.confidence), ("fn:orders/app/handlers.py:shipped", Confidence::Low));
    // A websocket's send is not a Kafka topic, and nothing waits on a marker.
    assert!(!g.nodes.iter().any(|n| n.id.contains("{env:") || n.id.contains("text")), "{:#?}", g.nodes.iter().map(|n| &n.id).collect::<Vec<_>>());
}

#[test]
fn python_messaging_reads_clients_names_and_wrappers() {
    // Each producer as `function > channel (confidence)`, each consumer as `channel < function`.
    let read = |files: &[(&str, &str)]| -> Vec<String> {
        let g = index_sources(files, &[]).unwrap();
        let mut out: Vec<String> = g
            .edges
            .iter()
            .filter_map(|e| match e.kind {
                marco_graph::EdgeKind::Requests => Some(format!(
                    "{} > {} ({:?})",
                    e.from.rsplit(':').next().unwrap(),
                    e.to.trim_start_matches("endpoint:topic:"),
                    e.provenance.confidence
                )),
                marco_graph::EdgeKind::Serves => {
                    Some(format!("{} < {}", e.from.trim_start_matches("endpoint:topic:"), e.to.rsplit(':').next().unwrap()))
                }
                _ => None,
            })
            .collect();
        out.sort();
        out
    };
    // A project class whose method has the library's name.
    let own = r#"
from confluent_kafka import Producer as CProducer
class Producer:
    def __init__(self):
        self.producer = CProducer({})
    def produce(self, payload):
        self.producer.produce("orders", payload)
"#;
    assert_eq!(read(&[("a.py", own)]), ["Producer.produce > orders (High)"]);
    // The same class around a client it is given, and a function beside it.
    let given = r#"
from kafka import KafkaProducer
class Producer:
    def __init__(self, producer):
        self.producer = producer
    def send(self, event):
        self.producer.send("main", event)
    def audit(self, event):
        self.producer.send("audit", event)
def emit(producer, e):
    producer.send("orders", e)
"#;
    assert_eq!(read(&[("a.py", given)]), ["Producer.audit > audit (Medium)", "Producer.send > main (Medium)", "emit > orders (Medium)"]);
    // A client made on first use, also imported.
    let lazy = r#"
import redis
_client = None
def init():
    global _client
    _client = redis.Redis()
def emit(m):
    _client.publish("orders", m)
"#;
    let user = "from .lazy import _client\ndef other(m):\n    _client.publish(\"news\", m)\n";
    assert_eq!(read(&[("app/lazy.py", lazy), ("app/user.py", user)]), ["emit > redis-channel:orders (High)", "other > redis-channel:news (High)"]);
    // Queue URLs asked for by name, and resources used on the spot.
    let sqs = r#"
import boto3
sqs = boto3.client("sqs")
res = boto3.resource("sqs")
QUEUE_URL = sqs.get_queue_url(QueueName="jobs")["QueueUrl"]
class Mailer:
    def __init__(self):
        self.url = sqs.get_queue_url(QueueName="mails")["QueueUrl"]
    def mail(self):
        sqs.send_message(QueueUrl=self.url, MessageBody="x")
def job():
    sqs.send_message(QueueUrl=QUEUE_URL, MessageBody="x")
def bill():
    res.get_queue_by_name(QueueName="bills").send_message(MessageBody="x")
"#;
    assert_eq!(read(&[("a.py", sqs)]), ["Mailer.mail > mails (High)", "bill > bills (High)", "job > jobs (High)"]);
    // A name that is only a placeholder names nothing; around a parameter it is the parameter.
    let templates = r#"
from kafka import KafkaConsumer, KafkaProducer
producer = KafkaProducer()
def publish(topic, payload):
    producer.send(f"{topic}", payload)
def place(o):
    publish("orders", o)
def region(o, r):
    producer.send(f"orders.{r}", o)
def anything(a, b, o):
    producer.send(f"{a}.{b}", o)
def run(topic):
    for m in KafkaConsumer(f"{topic}"):
        pass
"#;
    assert_eq!(read(&[("a.py", templates)]), ["place > orders (High)", "region > orders.{r} (Medium)"]);
    // Static wrappers, two topics in one call, a topic left at its default.
    let wrappers = r#"
from kafka import KafkaProducer
producer = KafkaProducer()
class Events:
    @staticmethod
    def publish(topic, payload):
        producer.send(topic, payload)
    @staticmethod
    def emit(payload, topic):
        producer.send(topic, payload)
    @classmethod
    def push(cls, topic, payload):
        producer.send(topic, payload)
def both(topic, dlq, m):
    producer.send(topic, m)
    producer.send(dlq, m)
def later(m, topic="later"):
    producer.send(topic, m)
def a(o): Events.publish("published", o)
def b(o): Events.emit("hello", "emitted")
def c(o): Events.push("pushed", o)
def d(o): both("orders", "orders.dlq", o)
def e(o): later(o)
"#;
    assert_eq!(
        read(&[("a.py", wrappers)]),
        ["a > published (High)", "b > emitted (High)", "c > pushed (High)", "d > orders (High)", "d > orders.dlq (High)", "e > later (High)"]
    );
    // `send`, `publish` and `subscribe` on anything else are not messaging.
    let others = r##"
import redis
from kafka import KafkaProducer
def a(sock): sock.send(b"PING", 0)
def b(slack): slack.send("#alerts", "disk full")
def c(emitter, cb): emitter.subscribe("click", cb)
def d(mqtt): mqtt.publish("sensors", 1)
def e(self): self.producer.send("guessed", 1)
"##;
    assert_eq!(read(&[("a.py", others)]), ["e > guessed (Medium)"]);
    // Clients from another module, a parameter's type and `with`; keyword and `**` forms.
    let clients = "import redis\nr = redis.Redis()\n";
    let redis = r#"
from redis import Redis
from .clients import r
class Feed:
    def __init__(self, conn: Redis):
        self.conn = conn
    def add(self, x):
        self.conn.xadd("feed", x)
def out(m):
    r.publish(channel="news", message=m)
def listen(h):
    p = r.pubsub()
    p.subscribe(**{"news": h})
def batch(x):
    with r.pipeline() as pipe:
        pipe.xadd("batch", x)
"#;
    assert_eq!(
        read(&[("app/clients.py", clients), ("app/feed.py", redis)]),
        [
            "Feed.add > redis-stream:feed (High)",
            "batch > redis-stream:batch (High)",
            "out > redis-channel:news (High)",
            "redis-channel:news < listen"
        ]
    );
    // Code outside every service reads the value its services agree on.
    let compose = |b: &str| {
        format!(
            "services:\n  a:\n    build: ./a\n    environment:\n      TOPIC: real-orders\n  b:\n    build: ./b\n    environment:\n      TOPIC: {b}\n"
        )
    };
    let bus = "import os\nfrom kafka import KafkaProducer\np = KafkaProducer()\ndef publish(m):\n    p.send(os.environ[\"TOPIC\"], m)\n";
    let consumer = "import os\nfrom kafka import KafkaConsumer\ndef run():\n    for m in KafkaConsumer(os.environ[\"TOPIC\"]):\n        pass\n";
    let shared = |b: &str| read(&[("docker-compose.yml", &compose(b)), ("common/bus.py", bus), ("b/app.py", consumer)]);
    assert_eq!(shared("real-orders"), ["publish > real-orders (Medium)", "real-orders < run"]);
    assert_eq!(shared("other"), ["other < run", "publish > {TOPIC} (Low)"]);
}

/// `from -> to @ function` for each update (`+ to @ function` when created) of a Kotlin machine.
fn kotlin_moves(g: &Graph, name: &str) -> Vec<String> {
    let id = format!("domain:kotlin:{name}");
    let m = g.state_machines.iter().find(|m| m.domain == id).unwrap_or_else(|| panic!("no machine {id}"));
    m.transitions
        .iter()
        .map(|t| {
            let at = t.function.rsplit(':').next().unwrap_or("");
            let from = if t.initial { "+".into() } else { format!("{} ->", t.from.join("|")) };
            format!("{from} {} @ {at}", t.to.join("|"))
        })
        .collect()
}

const KOTLIN_STATUS: &str = r#"
    package shop.model
    enum class Status(val label: String) {
        NEW("new"), PAID("paid"), SHIPPED("shipped"), CANCELLED("cancelled");
        fun isFinal() = this == SHIPPED || this == CANCELLED
    }
"#;

#[test]
fn kotlin_properties_and_guarded_assignments() {
    let order = r#"
        package shop.orders
        import shop.model.Status
        import shop.model.Status.PAID
        import shop.model.Status.SHIPPED as SENT
        import jakarta.persistence.*

        class Order(val id: Long, @Column(name = "status") var status: Status = Status.NEW) {
            val open: Boolean get() = status == Status.NEW || status == PAID
            fun pay() {
                require(status == Status.NEW) { "already paid" }
                this.status = PAID
            }
            fun ship() {
                if (status != PAID) throw IllegalStateException()
                status = SENT
            }
            fun cancel() {
                if (!open) return
                status = Status.CANCELLED
            }
            fun reopen() {
                when (status) {
                    Status.CANCELLED, PAID -> status = Status.NEW
                    else -> error("no")
                }
            }
            fun flip(ok: Boolean) { status = if (ok) PAID else Status.CANCELLED }
            // A parameter named like the property is not the property.
            fun local(status: Status) { if (status == PAID) this.status = Status.NEW }
        }
    "#;
    let service = r#"
        package shop.orders
        import shop.model.*
        class Orders(private val repo: Repo) {
            fun cancel(id: Long, other: Order) {
                val order = repo.find(id)
                check(order.status in listOf(Status.NEW, Status.PAID))
                order.status = Status.CANCELLED
            }
            fun wrong(order: Order, other: Order) {
                if (other.status != Status.NEW) return
                order.status = Status.PAID
            }
            fun finish(order: Order) {
                if (order.status.isFinal()) return
                order.apply { status = Status.SHIPPED }
            }
            fun open(): Order {
                val order = Order(1)
                order.status = Status.PAID
                return order
            }
            fun quick(order: Order) = if (order.id > 1) log() else order.status = Status.NEW
        }
    "#;
    // Another enum of the same name, unused: it takes neither the writes nor the plain id.
    let copy = "package client\nenum class Status { NEW, PAID }";
    let test = "package shop\nclass T { fun t(o: shop.orders.Order) { o.status = shop.model.Status.NEW } }";
    let g = index_sources(
        &[
            ("src/main/kotlin/Status.kt", KOTLIN_STATUS),
            ("src/main/kotlin/Order.kt", order),
            ("src/main/kotlin/Orders.kt", service),
            ("client/Status.kt", copy),
            ("src/test/kotlin/T.kt", test),
        ],
        &[],
    )
    .unwrap();
    assert_eq!(
        kotlin_moves(&g, "Status"),
        [
            "NEW -> PAID @ Order.pay",
            "PAID -> SHIPPED @ Order.ship",
            "NEW|PAID -> CANCELLED @ Order.cancel",
            "PAID|CANCELLED -> NEW @ Order.reopen",
            "* -> PAID|CANCELLED @ Order.flip",
            "* -> NEW @ Order.local",
            "NEW|PAID -> CANCELLED @ Orders.cancel",
            "* -> PAID @ Orders.wrong",
            "NEW|PAID -> SHIPPED @ Orders.finish",
            "+ PAID @ Orders.open",
            "* -> NEW @ Orders.quick",
        ]
    );
    let m = g.state_machines.iter().find(|m| m.domain == "domain:kotlin:Status").unwrap();
    assert!(m.lifecycle);
}

#[test]
fn kotlin_copies_branches_and_callers() {
    let order = r#"
        package shop.orders
        import shop.model.Status
        import shop.model.Status.*

        sealed interface Doc { val status: Status }
        data class Order(val id: Long, override val status: Status, val by: String?) : Doc

        fun create(id: Long) = Order(id, NEW, by = null)

        fun Order.advance(): Order {
            val (who, next) = when (status) {
                NEW -> null to PAID
                PAID -> by to SHIPPED
                SHIPPED, CANCELLED -> return this
            }
            return this.copy(by = who, status = next)
        }

        fun Order.undo() = copy(
            status = when (status) {
                PAID -> NEW
                else -> status
            },
        )

        private fun Order.move(to: Status) = this.copy(status = to)
        fun Order.pay(): Order {
            check(status == NEW)
            return move(PAID)
        }
        fun Order.drop(): Order = move(to = CANCELLED)
        fun Order.known(x: Status) = copy(status = x)
    "#;
    // Same name as the private function above: its calls are not that function's.
    let other = r#"
        package shop.other
        import shop.model.Status
        class Mover { fun move(to: Status) = println(to) }
        fun use(m: Mover) = m.move(Status.SHIPPED)
    "#;
    let g = index_sources(&[("src/Status.kt", KOTLIN_STATUS), ("src/Order.kt", order), ("src/Other.kt", other)], &[]).unwrap();
    assert_eq!(
        kotlin_moves(&g, "Status"),
        [
            "+ NEW @ create",
            "NEW -> PAID @ Order.advance",
            "PAID -> SHIPPED @ Order.advance",
            "PAID -> NEW @ Order.undo",
            "NEW -> PAID @ Order.move",
            "* -> CANCELLED @ Order.move"
        ]
    );
    let m = g.state_machines.iter().find(|m| m.domain == "domain:kotlin:Status").unwrap();
    let paid = m.transitions.iter().find(|t| t.function.ends_with(":Order.move") && t.to == ["PAID"]).unwrap();
    assert_eq!(paid.guards[0].caller.as_deref(), Some("Order.pay"), "the guard is in the function that passes the state");
}

#[test]
fn kotlin_observable_and_sealed_states() {
    let model = r#"
        package app
        sealed class UiState {
            object Idle : UiState()
            data object Loading : UiState()
            data class Failed(val why: String) : UiState()
        }
        sealed class Outcome { object Ok : Outcome(); object Bad : Outcome() }
        class Player {
            enum class Phase { STOPPED, PLAYING }
        }
        data class Screen(val phase: Player.Phase = Player.Phase.STOPPED, val outcome: Outcome = Outcome.Ok)

        class Model {
            private val _state = MutableStateFlow<UiState>(UiState.Idle)
            val state: StateFlow<UiState> = _state
            private val _screen = MutableStateFlow(Screen())
            var phase by mutableStateOf(Player.Phase.STOPPED)

            fun load() {
                if (_state.value is UiState.Loading) return
                _state.value = UiState.Loading
                try { fetch() } catch (e: Exception) { _state.value = UiState.Failed("x") }
            }
            fun reset() { _state.update { if (it is UiState.Failed) UiState.Idle else it } }
            fun play() {
                _screen.update { it.copy(phase = Player.Phase.PLAYING) }
                phase = Player.Phase.PLAYING
            }
        }
    "#;
    let g = index_sources(&[("src/Model.kt", model)], &[]).unwrap();
    assert_eq!(
        kotlin_moves(&g, "UiState"),
        ["Idle|Failed -> Loading @ Model.load", "Loading -> Failed @ Model.load", "Failed -> Idle @ Model.reset"],
        "the state a function wrote last is the one it moves on from"
    );
    assert_eq!(kotlin_moves(&g, "Phase"), ["* -> PLAYING @ Model.play", "* -> PLAYING @ Model.play"]);
    assert!(!g.state_machines.iter().any(|m| m.domain.ends_with(":Outcome")), "a sealed result is not a state");
}

/// What Kotlin functions over an `Order` with a `var status` move it from and to.
fn kotlin_order_moves(functions: &str) -> Vec<String> {
    let order = r#"
        package shop
        enum class St { NEW, PAID, SHIPPED, CANCELLED }
        class Order(var status: St = St.NEW, var other: Int = 0) {
            fun pay() { status = St.PAID }
            fun print() = println(status)
        }
    "#;
    let functions = format!("package shop\n{functions}");
    let g = index_sources(&[("src/Order.kt", order), ("src/F.kt", &functions)], &[]).unwrap();
    let moves = kotlin_moves(&g, "St");
    moves.into_iter().filter(|m| !m.ends_with(" @ Order.pay")).collect()
}

#[test]
fn kotlin_prior_states_end_at_the_last_change() {
    let after_new = |body: &str| kotlin_order_moves(&format!("fun f(o: Order, x: Boolean) {{ require(o.status == St.NEW)\n{body}\n}}"));
    let last = |body: &str| after_new(body).pop().unwrap();
    assert_eq!(last("o.print(); o.status = St.SHIPPED"), "NEW -> SHIPPED @ f");
    assert_eq!(last("o.status = St.PAID; o.status = St.SHIPPED"), "PAID -> SHIPPED @ f");
    assert_eq!(last("o.status = next(); o.status = St.SHIPPED"), "* -> SHIPPED @ f");
    assert_eq!(last("o.pay(); o.status = St.SHIPPED"), "* -> SHIPPED @ f");
    assert_eq!(last("if (x) { o.status = St.PAID }\no.status = St.SHIPPED"), "* -> SHIPPED @ f");
    assert_eq!(last("if (x) { o.status = St.PAID } else { o.status = St.CANCELLED }\no.status = St.SHIPPED"), "PAID|CANCELLED -> SHIPPED @ f");
    assert_eq!(last("o.apply { status = St.PAID }\no.status = St.SHIPPED"), "PAID -> SHIPPED @ f");
    assert_eq!(last("o?.let { it.status = St.PAID }\no.status = St.SHIPPED"), "* -> SHIPPED @ f");
    assert_eq!(last("while (x) { o.status = St.SHIPPED }"), "* -> SHIPPED @ f");
    assert_eq!(last("try { go(); o.status = St.PAID; go() } catch (e: Exception) { o.status = St.CANCELLED }"), "* -> CANCELLED @ f");
    // A click comes later, and a state that was saved is not the state now.
    assert_eq!(last("button.onClick { o.status = St.SHIPPED }"), "* -> SHIPPED @ f");
    assert_eq!(last("val before = o.status\no.status = St.PAID\nif (before == St.NEW) o.status = St.SHIPPED"), "PAID -> SHIPPED @ f");

    for later in ["scope.launch", "while (x)", "xs.forEach"] {
        let body = format!("val s = o.status\n{later} {{ if (s == St.NEW) o.status = St.PAID }}");
        assert_eq!(kotlin_order_moves(&format!("fun f(o: Order, x: Boolean) {{ {body} }}")), ["* -> PAID @ f"], "{later}");
    }
    let given = "fun pay(o: Order) { o.status = St.PAID }\nfun f(o: Order) { if (o.status != St.NEW) return\no.let(::pay)\no.status = St.SHIPPED }";
    assert_eq!(kotlin_order_moves(given), ["* -> PAID @ pay", "* -> SHIPPED @ f"]);
    let alias = "class H(var current: Order) { fun a(n: Order) { val previous = current\ncurrent = n\nif (previous.status != St.NEW) return\ncurrent.status = St.SHIPPED } }";
    assert_eq!(kotlin_order_moves(alias), ["* -> SHIPPED @ H.a"]);
    let same = "fun f(o: Order) { val p = o\nif (p.status != St.NEW) return\no.status = St.SHIPPED }";
    assert_eq!(kotlin_order_moves(same), ["NEW -> SHIPPED @ f"]);

    let when = "when (o.status) { St.NEW -> o.status = St.PAID; else -> return }\no.status = St.SHIPPED";
    assert_eq!(kotlin_order_moves(&format!("fun f(o: Order) {{ {when} }}")), ["NEW -> PAID @ f", "PAID -> SHIPPED @ f"]);
    // A branch that leaves for a reason not read leaves the others' states open.
    let odd = "when { o.status == St.NEW -> log(); x > 3 -> return; else -> log() }\no.status = St.SHIPPED";
    assert_eq!(kotlin_order_moves(&format!("fun f(o: Order, x: Int) {{ {odd} }}")), ["* -> SHIPPED @ f"]);
    let left = "when (o.status) { St.NEW, St.PAID -> log(); else -> { return // done\n } }\no.status = St.SHIPPED";
    assert_eq!(kotlin_order_moves(&format!("fun f(o: Order) {{ {left} }}")), ["NEW|PAID -> SHIPPED @ f"]);
    // Only the first write to a new object is part of making it.
    let made = "val o = Order()\no.status = St.PAID\no.status = St.SHIPPED";
    assert_eq!(kotlin_order_moves(&format!("fun f() {{ {made} }}")), ["+ PAID @ f", "PAID -> SHIPPED @ f"]);
}

#[test]
fn kotlin_guards_in_other_functions_give_the_prior_state() {
    let moves = |guard: &str, body: &str| {
        let of = format!("{guard}\nfun f(o: Order, x: Boolean): Any {{ {body}\no.status = St.SHIPPED\nreturn o }}");
        kotlin_order_moves(&of).into_iter().filter(|m| m.ends_with(" @ f")).collect::<Vec<_>>().join(", ")
    };
    let paid = "PAID -> SHIPPED @ f";
    let any = "* -> SHIPPED @ f";

    // A guard that throws, reading its argument, its receiver or the state itself.
    let throws = "fun guard(o: Order, why: String) { if (o.status != St.PAID) throw Bad(why) }";
    assert_eq!(moves(throws, "guard(o, \"x\")"), paid);
    assert_eq!(moves(throws, "guard(why = \"x\", o = o)"), paid);
    assert_eq!(moves(throws, "guard(other(), \"x\")"), any, "another object");
    assert_eq!(moves(throws, "if (x) guard(o, \"x\")"), any, "only sometimes run");
    assert_eq!(moves("fun Order.guard() { require(status == St.PAID) }", "o.guard()"), paid);
    assert_eq!(moves("fun guard(s: St) { require(s == St.PAID) }", "guard(o.status)"), paid);
    assert_eq!(moves("fun St.guard() { check(this == St.PAID) }", "o.status.guard()"), paid);
    assert_eq!(moves("fun a(o: Order) { b(o) }\nfun b(o: Order) = require(o.status == St.PAID)", "a(o)"), paid);
    assert_eq!(moves("fun a(o: Order) { b(o) }\nfun b(o: Order) { require(o.status == St.PAID) }", "a(o)"), paid);

    // A project's own `require`, and one behind another.
    let own = "inline fun failIf(bad: Boolean, code: Int = 1, why: () -> String) { if (bad) { throw Bad(why()) } }
        inline fun failUnless(ok: Boolean, why: () -> String) { failIf(!ok) { why() } }";
    assert_eq!(moves(own, "failIf(o.status != St.PAID) { \"x\" }"), paid);
    assert_eq!(moves(own, "failUnless(o.status == St.PAID) { \"x\" }"), paid);
    assert_eq!(moves(own, "failUnless(x) { \"x\" }"), any);
    assert_eq!(moves("fun note(b: Boolean) { if (b) log() }", "note(o.status == St.PAID)"), any);

    // A guard that returns an error value.
    let either = r#"
        fun Order.can(who: Int): Either<E, Unit> {
            if (who == 3) return E.Who.left()
            return when (status) {
                St.PAID -> if (who == 1) E.Mine.left() else Unit.right()
                St.NEW, St.SHIPPED, St.CANCELLED -> E.Wrong(status).left()
            }
        }
        fun Order.may(who: Int): Either<E, Unit> {
            when (status) { St.PAID -> Unit; else -> return E.Wrong(status).left() }
            if (who == 1) { return E.Mine.left() }
            return Unit.right()
        }
        fun Order.both(who: Int) = can(who).mapLeft { E.Other(it) }
    "#;
    for guard in ["can", "may", "both"] {
        assert_eq!(moves(either, &format!("o.{guard}(1).onLeft {{ return it.left() }}")), paid, "{guard}");
        assert_eq!(moves(either, &format!("val u = o.{guard}(1).getOrElse {{ throw Bad(it) }}")), paid, "{guard}");
        assert_eq!(moves(either, &format!("if (o.{guard}(1).isLeft()) return 1")), paid, "{guard}");
        assert_eq!(moves(either, &format!("o.{guard}(1)")), any, "{guard}: the error is dropped");
        assert_eq!(moves(either, &format!("o.{guard}(1).onLeft {{ log(it) }}")), any, "{guard}: the error is only logged");
        assert_eq!(moves(either, &format!("o.{guard}(1).onLeft {{ return@onLeft }}")), any, "{guard}: only the lambda is left");
    }
    // One way through that says nothing of the state leaves it open.
    let open = "fun Order.can(who: Int): Either<E, Unit> { if (who == 1) return Unit.right()\nreturn if (status == St.PAID) Unit.right() else E.Wrong.left() }";
    assert_eq!(moves(open, "o.can(1).onLeft { return it.left() }"), any);
    let unread = "fun Order.can(): Either<E, Unit> = if (status == St.PAID) Unit.right() else other()";
    assert_eq!(moves(unread, "o.can().onLeft { return it.left() }"), any, "`other()` may be a success");

    // Yes or no, with arguments.
    let asks = "fun can(o: Order, who: Int): Boolean { if (who == 1) return false\nreturn o.status == St.PAID && who > 2 }";
    assert_eq!(moves(asks, "if (!can(o, 1)) return 1"), paid);
    assert_eq!(moves(asks, "if (can(o, 1)) return 1"), any, "`false` has other reasons");
    let when = "fun Order.can(who: Int) = when (status) { St.PAID -> true; St.NEW, St.SHIPPED, St.CANCELLED -> false }";
    assert_eq!(moves(when, "require(o.can(1))"), paid);
    assert_eq!(moves(when, "check(!o.can(1))"), "NEW|SHIPPED|CANCELLED -> SHIPPED @ f");

    // Two functions a call may mean must both say so.
    let two = "fun guard(o: Order) { require(o.status == St.PAID) }\nfun guard(o: Order, n: Int = 1) { log() }";
    assert_eq!(moves(two, "guard(o)"), any);
    // A guard that changes the state says nothing of the state before.
    let changes = "fun guard(o: Order) { require(o.status == St.PAID)\no.status = St.NEW }";
    assert_eq!(moves(changes, "guard(o)"), any);
    // A name bound here is not the function.
    let local = "fun guard(o: Order) { require(o.status == St.PAID) }";
    assert_eq!(moves(local, "val guard = { p: Order -> log(p) }\nguard(o)"), any);
    // A guard that calls itself ends.
    assert_eq!(moves("fun guard(o: Order) { guard(o) }", "guard(o)"), any);

    // One that may not run at all.
    let nullable = "class V { fun guard(o: Order) { require(o.status == St.PAID) }\nfun can(o: Order): Either<E, Unit> = if (o.status == St.PAID) Unit.right() else E.Wrong.left() }\nval v: V? = find()";
    assert_eq!(moves(nullable, "v!!.guard(o)"), paid);
    assert_eq!(moves(nullable, "v?.guard(o)"), any);
    assert_eq!(moves(nullable, "v?.can(o)?.onLeft { return it }"), any);
    // Functions that ask each other.
    let asks =
        "fun Order.a(): Boolean = if (other > 1) status == St.PAID else b()\nfun Order.b(): Boolean = when (status) { St.PAID -> a(); else -> b() }";
    assert_eq!(moves(asks, "if (!o.a()) return 1"), any);

    // A project's own `check` that takes something else, and an `error` that comes back.
    assert_eq!(moves("fun check(o: Order) { log() }", "check(o.status == St.PAID)"), paid);
    assert_eq!(moves("fun check(b: Boolean) { log() }", "check(o.status == St.PAID)"), any);
    let error = "fun error(s: String) { log(s) }\nfun guard(o: Order) { if (o.status != St.PAID) error(\"x\") }";
    assert_eq!(moves(error, "guard(o)"), any);
    assert_eq!(moves(&error.replace("(s: String)", "(s: String): Nothing"), "guard(o)"), paid);

    // The function in the nearest scope is meant, also a property that holds one.
    let scoped = |class: &str, body: &str| {
        let own = "fun guard(o: Order) { require(o.status == St.PAID) }";
        kotlin_order_moves(&format!("{own}\n{class} {{\n{body}\n}}")).pop().unwrap()
    };
    let ship = "guard(o)\no.status = St.SHIPPED";
    let quiet = "fun guard(o: Order) { log(o) }";
    assert_eq!(scoped("class S", &format!("fun f(o: Order) {{ {ship} }}")), "PAID -> SHIPPED @ S.f");
    assert_eq!(scoped("class S(private val guard: (Order) -> Unit)", &format!("fun f(o: Order) {{ {ship} }}")), "* -> SHIPPED @ S.f");
    assert_eq!(scoped("class S", &format!("{quiet}\ninner class J {{\nfun f(o: Order) {{ {ship} }}\n}}")), "* -> SHIPPED @ S.J.f");
    assert_eq!(scoped("class S", &format!("{quiet}\nfun f(o: Order, c: Bag) {{ with(c) {{ {ship} }} }}")), "* -> SHIPPED @ S.f");
    // A lambda can stand for a `fun interface`.
    for (kind, from) in [("fun interface", "*"), ("interface", "PAID")] {
        let rule =
            format!("{kind} Rule {{\nfun ok(o: Order)\n}}\nclass Strict : Rule {{\noverride fun ok(o: Order) {{ require(o.status == St.PAID) }}\n}}");
        let given = format!("{rule}\nfun f(r: Rule, o: Order) {{ r.ok(o)\no.status = St.SHIPPED }}");
        assert_eq!(kotlin_order_moves(&given), [format!("{from} -> SHIPPED @ f")], "{kind}");
    }

    let inherited = "interface Base {\nfun ok(o: Order)\n}\nfun interface Rule : Base\nclass Strict : Rule {\noverride fun ok(o: Order) { require(o.status == St.PAID) }\n}";
    assert_eq!(moves(&format!("{inherited}\nval r: Rule = find()"), "r.ok(o)"), any);
    // So can an entry of an enum, and what a class delegates to.
    let entry = |own: &str| {
        format!("enum class Rule {{\nA {{\n{own}\n}},\nB;\nopen fun ok(o: Order) {{ require(o.status == St.PAID) }}\n}}\nval r: Rule = find()")
    };
    assert_eq!(moves(&entry("fun other() { log() }"), "r.ok(o)"), paid);
    assert_eq!(moves(&entry("override fun ok(o: Order) { log() }"), "r.ok(o)"), any);
    let by = "interface Rule {\nfun ok(o: Order) { require(o.status == St.PAID) }\n}";
    assert_eq!(moves(&format!("{by}\nclass S : Rule {{\n}}\nval s = S()"), "s.ok(o)"), paid);
    assert_eq!(moves(&format!("{by}\nclass S(r: Rule) : Rule by r {{\n}}\nval s = S(find())"), "s.ok(o)"), any);
    assert_eq!(moves("fun Any.ok(o: Order) { require(o.status == St.PAID) }\nval l: LibThing = find()", "l.ok(o)"), any);

    // `error` that is only declared, or a lambda; and one that shows it throws.
    let on_error = |class: &str, own: &str| {
        kotlin_order_moves(&format!("{class} {{\n{own}\nfun f(o: Order) {{ if (o.status != St.PAID) error(\"x\")\no.status = St.SHIPPED }}\n}}"))
            .pop()
            .unwrap()
    };
    assert_eq!(on_error("abstract class S", "abstract fun error(s: String)"), "* -> SHIPPED @ S.f");
    assert_eq!(on_error("class S(private val error: (String) -> Unit)", ""), "* -> SHIPPED @ S.f");
    for throws in
        ["fun error(s: String) = throw Bad(s)", "fun error(s: String) = kotlin.error(s)", "fun error(s: String): kotlin.Nothing { throw Bad(s) }"]
    {
        assert_eq!(on_error("class S", throws), "PAID -> SHIPPED @ S.f", "{throws}");
    }

    // The `this` of the guard is not always the one that is written.
    let own = "var status: St = St.NEW\nprivate fun ready() { require(status == St.PAID) }";
    let whose = |body: &str| {
        kotlin_order_moves(&format!("class Gate {{\nvar status: St = St.PAID\noperator fun invoke() {{ require(status == St.PAID) }}\n}}\nclass S {{\nval gate = Gate()\n{own}\n{body}\n}}")).pop().unwrap()
    };
    assert_eq!(whose("fun f() { ready()\nstatus = St.SHIPPED }"), "PAID -> SHIPPED @ S.f");
    assert_eq!(whose("fun f() { fun near() { require(status == St.PAID) }\nnear()\nstatus = St.SHIPPED }"), "PAID -> SHIPPED @ S.f");
    assert_eq!(whose("fun Order.f() { ready()\nstatus = St.SHIPPED }"), "* -> SHIPPED @ S.Order.f");
    assert_eq!(whose("fun f(o: Order) { o.apply { ready()\nstatus = St.SHIPPED } }"), "* -> SHIPPED @ S.f");
    assert_eq!(whose("fun f() { gate()\nstatus = St.SHIPPED }"), "* -> SHIPPED @ S.f");
    let inner = "val open get() = status == St.PAID\ninner class J {\nvar status: St = St.NEW\nfun f() { GUARD\nstatus = St.SHIPPED }\n}";
    assert_eq!(whose(&inner.replace("GUARD", "ready()")), "* -> SHIPPED @ S.J.f");
    assert_eq!(whose(&inner.replace("GUARD", "if (!open) return")), "* -> SHIPPED @ S.J.f");

    // The answer an enum's entries are made with.
    let flags = r#"
        package shop
        enum class Flag(private val open: Boolean, val code: Int = 1) { A(true), B(open = true, code = 2), C(false);
            fun open() = open
        }
        class Door(var flag: Flag) {
            fun open() = flag.open()
            fun shut() { if (!open()) return
                flag = Flag.C }
        }
    "#;
    let g = index_sources(&[("src/Door.kt", flags)], &[]).unwrap();
    assert_eq!(kotlin_moves(&g, "Flag"), ["A|B -> C @ Door.shut"]);
    // Not when it can change, or a function of the name answers in its own way.
    let can_change = flags.replace("private val open", "var open").replace("fun open() = open\n", "\n").replace("flag.open()", "flag.open");
    let own_way = flags.replace("fun open() = open\n", "fun open(): Boolean { if (odd()) return true\nreturn open }\n");
    for source in [can_change, own_way] {
        let g = index_sources(&[("src/Door.kt", &source)], &[]).unwrap();
        assert_eq!(kotlin_moves(&g, "Flag"), ["* -> C @ Door.shut"], "{source}");
    }
}

#[test]
fn kotlin_objects_and_members_of_one_name_are_told_apart() {
    let shadowed = r#"
        fun a(order: Order, others: List<Order>) {
            if (order.status != St.NEW) return
            others.forEach { order -> order.status = St.PAID }
            for (order in others) { order.status = St.CANCELLED }
        }
        fun b(xs: List<Order>, ys: List<Order>) {
            xs.forEach { if (it.status == St.NEW) ys.forEach { it.status = St.SHIPPED } }
        }
        fun c(xs: List<Order>) { xs.forEach { if (it.status == St.NEW) it.status = St.SHIPPED } }
    "#;
    assert_eq!(kotlin_order_moves(shadowed), ["* -> PAID @ a", "* -> CANCELLED @ a", "* -> SHIPPED @ b", "NEW -> SHIPPED @ c"]);

    // `Order` answers in a way that is not read, so `Cart` must not answer for it.
    let answers = r#"
        class Ticket { var status = St.NEW
            val startedNew = status == St.NEW
            fun isOpen(): Boolean { log(); return status == St.PAID }
            fun isOdd(): Boolean { log(); return status == St.PAID || odd() }
            fun go() { if (startedNew) status = St.SHIPPED } }
        class Cart { var status = St.NEW
            fun isOpen() = status == St.NEW
            fun isOdd() = status == St.NEW }
        fun f(t: Ticket) { if (t.isOdd()) t.status = St.SHIPPED }
        fun g(t: Ticket) { if (t.isOpen()) t.status = St.SHIPPED }
    "#;
    assert_eq!(kotlin_order_moves(answers), ["* -> SHIPPED @ Ticket.go", "* -> SHIPPED @ f", "PAID -> SHIPPED @ g"]);

    // A set's `add` is not the order's.
    let named = r#"
        class Bag { var status = St.NEW
            fun add(s: St) { status = s } }
        fun f(bag: Bag, seen: MutableSet<St>) { bag.add(St.PAID); seen.add(St.CANCELLED) }
    "#;
    assert_eq!(kotlin_order_moves(named), ["* -> PAID @ Bag.add"]);
    let private = r#"
        class R(val o: Order) {
            private fun add(s: St) { o.status = s }
            fun go() { val set = mutableSetOf<St>(); set.add(St.CANCELLED); add(St.PAID) }
        }
    "#;
    assert_eq!(kotlin_order_moves(private), ["* -> PAID @ R.add"]);
}

#[test]
fn kotlin_copies_put_back_are_the_new_state() {
    let ui = r#"
        package app
        enum class St { NEW, PAID, SHIPPED, CANCELLED }
        data class Ui(val status: St = St.NEW, val n: Int = 0)
        class Vm {
            private val _ui = MutableStateFlow(Ui())
            fun load() {
                if (_ui.value.status != St.NEW) return
                _ui.update { it.copy(status = St.PAID) }
                _ui.update { it.copy(n = 1) }
                _ui.update { it.copy(status = St.SHIPPED) }
            }
            fun local(first: Ui) {
                var u = first
                require(u.status == St.NEW)
                u = u.copy(status = St.PAID)
                u = u.copy(status = St.CANCELLED)
            }
        }
    "#;
    let g = index_sources(&[("src/Vm.kt", ui)], &[]).unwrap();
    assert_eq!(
        kotlin_moves(&g, "St"),
        ["NEW -> PAID @ Vm.load", "PAID -> SHIPPED @ Vm.load", "NEW -> PAID @ Vm.local", "PAID -> CANCELLED @ Vm.local"]
    );
}

/// The calls between Kotlin functions in a graph, as `Owner.caller -> Owner.callee`; `?` marks one that is not certain.
fn kotlin_calls(files: &[(&str, &str)]) -> Vec<String> {
    let g = index_sources(files, &[]).unwrap();
    let short = |id: &str| id.splitn(3, ':').nth(2).unwrap().to_string();
    let mut out: Vec<String> = g
        .edges
        .iter()
        .filter(|e| e.kind == marco_graph::EdgeKind::Calls)
        .map(|e| {
            let sure = if e.provenance.confidence == marco_graph::Confidence::High { "" } else { " ?" };
            format!("{} -> {}{sure}", short(&e.from), short(&e.to))
        })
        .collect();
    out.sort();
    out
}

const KOTLIN_ORDER: &str = "package shop.model\nenum class St { NEW, PAID, SHIPPED }\nopen class Order(var status: St, val id: Long) { fun ship() { status = St.SHIPPED }\n fun shipTo(to: String) { status = St.SHIPPED } }\nclass User { fun ship() { println() } }\n";

#[test]
fn kotlin_endpoints_lead_to_the_writes_behind_them() {
    let web = r#"
        package shop.web
        import shop.orders.OrderService
        @RestController
        @RequestMapping("/orders")
        class OrderController(private val service: OrderService) {
            @PostMapping("/{id}/pay")
            fun pay(@PathVariable id: Long) = service.pay(id)
            @GetMapping("/{id}")
            fun get(@PathVariable id: Long) = service.get(id)
        }
    "#;
    let service = r#"
        package shop.orders
        import shop.model.Order
        import shop.model.St
        interface OrderService { fun pay(id: Long); fun get(id: Long): Order }
        class DefaultOrderService(private val repo: OrderRepository) : OrderService {
            override fun pay(id: Long) {
                val order = repo.findByIdOrNull(id) ?: throw NotFound()
                order.markPaid()
                order.ship()
            }
            override fun get(id: Long) = repo.findById(id).orElseThrow()
        }
        interface OrderRepository : JpaRepository<Order, Long>
        fun Order.markPaid() { status = St.PAID }
        // Not what the controller calls.
        class Till { fun pay(id: Long) { Order(St.NEW, id).ship() } }
    "#;
    let files = [("src/Order.kt", KOTLIN_ORDER), ("src/web/Web.kt", web), ("src/orders/Orders.kt", service)];
    assert_eq!(
        kotlin_calls(&files),
        [
            "DefaultOrderService.pay -> Order.markPaid",
            "DefaultOrderService.pay -> Order.ship",
            "OrderController.pay -> DefaultOrderService.pay",
            "Till.pay -> Order.ship",
        ]
    );
}

#[test]
fn kotlin_calls_resolve_by_the_type_of_the_receiver() {
    let app = |body: &str| {
        let src = format!(
            "package shop\nimport shop.model.*\nimport arrow.core.Either\n\
             class Err\nclass Paid : Order(St.NEW, 1) {{ fun close() {{ status = St.SHIPPED }} }}\nclass Orders(val all: List<Order>) : List<Order> by all\n\
             data class Line(val user: User, val order: Order)\nclass Box<T>(val held: T) {{ fun open(): T = held }}\n\
             fun load(id: Long): Either<Err, Order> = TODO()\nfun <T> read(f: (T) -> Unit) {{}}\nfun each(f: (Order, User) -> Unit) {{}}\n{body}"
        );
        kotlin_calls(&[("src/Order.kt", KOTLIN_ORDER), ("src/App.kt", &src)])
    };
    // Each of these calls `ship` on an order.
    for order in [
        "fun f(xs: List<Order>) { xs.first().ship() }",
        "fun f(xs: List<Order>) { xs.filter { it.id > 1 }.forEach { it.ship() } }",
        "fun f(xs: List<Order>) { for (x in xs) x.ship() }",
        "fun f(xs: Orders) { xs.forEach { o -> o.ship() } }",
        "fun f(xs: Map<String, Order>) { xs[\"a\"]?.ship() }",
        "fun f() { load(1).getOrElse { return }.ship() }",
        "fun f() { load(1).map { it.ship() } }",
        "fun f() { load(1).fold({ println(it) }, { it.ship() }) }",
        "fun f(line: Line) { val (_, o) = line; o.ship() }",
        "fun f(b: Box<Order>) { b.open().ship(); }",
        "fun f() { read<Order> { it.ship() } }",
        "fun f() { each { o, u -> o.ship(); u.ship() } }",
        "fun f(o: Order?) { o?.apply { ship() } }",
        "fun f(o: Order) { with(o) { ship() } }",
        "fun f(x: Any) { (x as Order).ship() }",
        "fun f(x: Any) { if (x is Order && x.id > 1) x.ship() }",
        "fun f(x: Any) { if (x !is Order) return\n x.ship() }",
        "fun f(x: Any) { when (x) { is Order -> x.ship() } }",
        "fun f(o: Order) { val g = o::ship }",
        "fun f(x: Order) { if (x is Runnable) x.ship() }",
        "fun f(xs: List<Order>) { xs.forEach { runBlocking { it.ship() } } }",
        "fun f(all: Map<User, Order>) { for ((u, o) in all) { u.ship(); o.ship() } }",
        "fun f(all: Map<User, Order>) { all.forEach { (u, o) -> u.ship(); o.ship() } }",
        "fun f(all: Map<User, Order>) { all.forEach { it.value.ship() } }",
        "fun f(o: User) { try { g() } catch (o: Order) { o.ship() } }",
        "fun edit(block: Order.() -> Unit) {}\nfun f() { edit { ship() } }",
        "interface Store { fun find(id: Int): Order }\nfun f(s: Store) { s.find(1).ship() }",
        "fun pick(id: Int): User = User()\nfun pick(name: String): Order = TODO()\nfun f(name: String) { pick(name).ship() }",
        "fun <T : Order> f(x: T) { x.ship() }",
    ] {
        assert_eq!(app(order), ["f -> Order.ship"], "{order}");
    }
    // These do not, or do not say.
    for other in [
        "fun f(xs: List<User>) { xs.first().ship() }",
        "fun f(x: Any) { x.ship() }",
        "fun f(x: Any) { if (x !is Order) x.ship() }",
        "fun f(x: Any) { if (x is Order) println()\n x.ship() }",
        "fun f(x: Any) { when (x) { !is Order -> x.ship() } }",
        "fun f(xs: List<Any>, ys: List<User>) { xs.forEach { if (it !is Order) return\n ys.forEach { it.ship() } } }",
        "fun f(o: Order) { o.ship(1, 2) }",
        "fun f(xs: Map<Order, User>) { xs.forEach { it.ship() } }",
        "fun f(order: Order) { val order = User()\n order.ship() }",
        "fun f(c: Boolean) { val x = if (c) Order(St.NEW, 1) else User()\n x.ship() }",
        "fun f(lib: Lib) { val x = lib.find() ?: Order(St.NEW, 1)\n x.ship() }",
        "fun f(a: Any, b: Any) { var x = a\n if (x !is Order) return\n x = b\n x.ship() }",
        "fun f(a: Any, bs: List<Any>) { var x = a\n if (x is Order) { for (b in bs) { x.ship()\n x = b } } }",
        "class C(order: Order) { private val order: User = User()\n fun f() { order.ship() } }",
        "fun User.ship(n: Int) {}\nfun f(u: User) { u.ship(1) }",
    ] {
        assert_eq!(app(other), Vec::<String>::new(), "{other}");
    }
}

#[test]
fn kotlin_calls_without_a_receiver_follow_scope() {
    let a = r#"
        package shop.a
        import shop.model.*
        import shop.b.shipAll
        import shop.b.Desk.stamp
        open class Base { fun inherited(o: Order) { o.ship() }
            open fun over(o: Order) { o.ship() } }
        class Service(private val payOrder: PayOrder) : Base() {
            init { start(Order(St.NEW, 1)) }
            private fun start(o: Order) { o.ship() }
            override fun over(o: Order) { super.over(o) }
            fun a(o: Order) { inherited(o) }
            fun b(o: Order) { shipAll(o) }
            fun c(o: Order) { payOrder(o) }
            fun d(o: Order) { helper(o) }
            fun e(o: Order) { fun helper(x: Order) { x.shipTo("") }; helper(o) }
            fun f(o: Order, helper: (Order) -> Unit) { helper(o) }
            fun g(o: Order) { make(o); stamp(o) }
            fun h(os: List<Order>) { os.forEach(::helper) }
            fun i(o: Order) { hidden(o) }
            companion object { fun make(o: Order) { o.ship() } }
        }
        class PayOrder { operator fun invoke(o: Order) { o.ship() } }
        fun helper(o: Order) { o.ship() }
        fun build() = Service(PayOrder())
    "#;
    let b = r#"
        package shop.b
        import shop.model.Order
        fun shipAll(o: Order, times: Int = 1) { o.ship() }
        object Desk {
            fun stamp(o: Order) { o.ship() }
        }
    "#;
    let c = "package shop.a\nimport shop.model.Order\nprivate fun hidden(o: Order) { o.ship() }\n";
    let found = kotlin_calls(&[("src/Order.kt", KOTLIN_ORDER), ("src/A.kt", a), ("src/B.kt", b), ("src/C.kt", c)]);
    let found: Vec<&str> = found.iter().map(String::as_str).filter(|c| !c.ends_with("-> Order.ship")).collect();
    assert_eq!(
        found,
        [
            "Service.a -> Base.inherited",
            "Service.b -> shipAll",
            "Service.c -> PayOrder.invoke",
            "Service.d -> helper",
            "Service.e -> Service.e.helper",
            "Service.e.helper -> Order.shipTo",
            "Service.g -> Desk.stamp",
            "Service.g -> Service.make",
            "Service.h -> helper",
            "Service.new Service -> Service.start",
            "Service.over -> Base.over",
            "build -> Service.new Service",
        ]
    );
}

#[test]
fn kotlin_ktor_routes_each_have_their_own_handler() {
    let app = r#"
        package shop
        import shop.model.*
        fun Application.module(orders: Orders) { routing { route("/api") { orderRoutes(orders) } } }
        fun Route.orderRoutes(orders: Orders) {
            route("/orders") {
                get { call.respond(orders.list()) }
                post("/{id}/ship") { orders.ship(call.id()) }
                put("/{id}") { with(cache) { get("key") { orders.ship(1) } } }
                delete("/{id}") { val order = orders.current; order.status = St.NEW }
            }
        }
        class Orders(val current: Order) { fun ship(id: Long) { current.ship() }
            fun list() = listOf(current) }
    "#;
    let g = index_sources(&[("src/Order.kt", KOTLIN_ORDER), ("src/App.kt", app)], &[]).unwrap();
    let leads = |from: &str, kind| -> Vec<&str> { g.edges.iter().filter(|e| e.kind == kind && e.from == from).map(|e| e.to.as_str()).collect() };
    let served = |route: &str| leads(&format!("endpoint:http:{route}"), marco_graph::EdgeKind::Serves);
    assert_eq!(served("POST /api/orders/:id/ship"), ["fn:src/App.kt:orderRoutes.POST /orders/:id/ship"]);
    assert_eq!(leads("fn:src/App.kt:orderRoutes.POST /orders/:id/ship", marco_graph::EdgeKind::Calls), ["fn:src/App.kt:Orders.ship"]);
    assert_eq!(leads(served("PUT /api/orders/:id")[0], marco_graph::EdgeKind::Calls), ["fn:src/App.kt:Orders.ship"]);
    assert_eq!(served("GET /api/orders/key"), Vec::<&str>::new());
    assert_eq!(leads(served("GET /api/orders")[0], marco_graph::EdgeKind::Calls), Vec::<&str>::new());
    assert_eq!(leads(served("DELETE /api/orders/:id")[0], marco_graph::EdgeKind::Writes).len(), 1);
}

#[test]
fn kotlin_guards_are_about_the_nearest_this() {
    let moves = |code: &str| {
        let of = format!(
            "fun Order.edit(block: Order.() -> Unit) {{ block() }}
            fun Order.guard() {{ require(status == St.PAID) }}
            class Note {{ var text = \"\" }}
            {code}"
        );
        let moves = kotlin_order_moves(&of).into_iter().filter_map(|m| {
            let (change, function) = m.split_once(" @ ")?;
            (function.rsplit('.').next() == Some("f")).then(|| format!("{change} @ f"))
        });
        moves.collect::<Vec<_>>().join(", ")
    };
    let svc = |body: &str| {
        moves(&format!(
            "class Svc {{\nvar status: St = St.NEW\nval isPaid get() = status == St.PAID\nfun ready() {{ require(status == St.PAID) }}\n{body}\n}}"
        ))
    };
    let paid = "PAID -> SHIPPED @ f";
    let any = "* -> SHIPPED @ f";

    // `o.edit { }` has the order as `this`, not the service.
    for guard in ["guard()", "this.guard()", "if (status != St.PAID) return@edit", "if (this.status != St.PAID) return@edit"] {
        assert_eq!(svc(&format!("fun f(o: Order) {{ o.edit {{\n{guard}\nthis@Svc.status = St.SHIPPED\n}} }}")), any, "{guard}");
        assert_eq!(svc(&format!("fun f(o: Order) {{ o.edit {{\n{guard}\nstatus = St.SHIPPED\n}} }}")), paid, "{guard}");
    }
    assert_eq!(svc("fun Order.f() {\nguard()\nthis@Svc.status = St.SHIPPED\n}"), any, "the order is not the service");
    // The object of a builder is not one that is meant.
    assert_eq!(svc("fun f() { val s = buildString {\nready()\nstatus = St.SHIPPED\n} }"), paid);

    // A getter of the class around is about that class's state, unless the inner one has its own.
    let inner = |own: &str| svc(&format!("inner class In {{\n{own}\nfun f() {{\nif (!isPaid) return\nstatus = St.SHIPPED\n}}\n}}"));
    assert_eq!(inner(""), paid);
    assert_eq!(inner("var status: St = St.NEW"), any);
    assert_eq!(svc("fun Note.f() {\nif (!isPaid) return\nstatus = St.SHIPPED\n}"), paid);

    // A variable called `error` hides Kotlin's only if it can be called.
    let error = |set: &str| moves(&format!("fun f(o: Order) {{\n{set}\nif (o.status != St.PAID) error(\"x\")\no.status = St.SHIPPED\n}}"));
    assert_eq!(error("val error = lookup()"), paid);
    assert_eq!(error("val error = { s: String -> println(s) }"), any);
    assert_eq!(error("val error = ::println"), any);

    // Only an entry of the enum the guard is in can replace it.
    let entry = |m: &str| {
        moves(&format!(
            "enum class Mode {{\nALL {{\noverride fun allows(o: Order) = true\n}},\nSOME;\nopen fun allows(o: Order) = o.status == St.PAID\n}}
            open class Checker {{\nopen fun allows(o: Order) = o.status == St.PAID\n}}
            fun f(m: {m}, o: Order) {{\nif (!m.allows(o)) return\no.status = St.SHIPPED\n}}"
        ))
    };
    assert_eq!(entry("Mode"), any);
    assert_eq!(entry("Checker"), paid);
    // `T : Order` is an order.
    assert_eq!(moves("fun <T : Order> f(o: T) {\no.guard()\no.status = St.SHIPPED\n}"), paid);
}

#[test]
fn kotlin_not_is_a_boolean_only_where_no_class_has_its_own() {
    let source = r#"
        package shop
        import shop.model.*
        class Spec {
            operator fun not(): Spec = this
        }
        fun take(b: Boolean, o: Order) { o.status = St.PAID }
        class R {
            fun take(s: Spec, o: Order) { o.status = St.SHIPPED }
            fun go(s: Spec, o: Order) { take(!s, o) }
            fun more(a: Int, o: Order) { take(a > 1, o) }
        }
    "#;
    assert_eq!(kotlin_calls(&[("src/Order.kt", KOTLIN_ORDER), ("src/R.kt", source)]), ["R.go -> R.take", "R.more -> take"]);
}

#[test]
fn kotlin_overloads_and_overrides_follow_the_types_that_are_known() {
    let app = |body: &str| {
        let src = format!(
            "package shop\nimport lib.map\nimport shop.model.*\nval reg = Order(St.NEW, 1)\nopen class Ev\nclass Refund : Ev()\n\
             open class Hd {{\n open fun handle() {{ reg.ship() }}\n}}\nclass Aud : Hd() {{\n override fun handle() {{ reg.ship() }}\n}}\n{body}"
        );
        let found = kotlin_calls(&[("src/Order.kt", KOTLIN_ORDER), ("src/App.kt", &src)]);
        found.into_iter().filter(|c| !c.contains("-> Order.ship")).collect::<Vec<_>>()
    };
    let pay = "open class P {\n fun pay(e: Ev) { reg.ship() }\n fun scale(x: Float) { reg.ship() }\n fun load(id: BigDecimal) { reg.ship() }\n}\n\
               class Q : P() {\n fun pay(e: Refund) { reg.ship() }\n fun load(id: UUID) { reg.ship() }\n}\n";
    let repo = "interface Repo {\n fun save(x: Int, flush: Boolean = true)\n}\nclass Db : Repo {\n override fun save(x: Int, flush: Boolean) { reg.ship() }\n}\n";
    let bases =
        "open class Other {\n open fun put() { reg.ship() }\n}\nclass Thing : Other()\nopen class Base1 {\n open fun put() { reg.ship() }\n}\n";
    let sides = "interface I {\n fun go() { reg.ship() }\n}\ninterface J {\n fun go() { reg.ship() }\n}\n";
    for (body, expected) in [
        // A parameter does not take a wider type than its own, unless nothing else fits.
        (format!("{pay}fun f(q: Q, e: Ev) {{ q.pay(e) }}"), vec!["f -> P.pay"]),
        (format!("{pay}fun f(q: Q, e: Refund) {{ q.pay(e) }}"), vec!["f -> Q.pay"]),
        ("class R {\n fun pay(e: Refund) { reg.ship() }\n}\nfun f(r: R, e: Ev) { r.pay(e) }".into(), vec!["f -> R.pay ?"]),
        ("class R {\n fun pay(e: Refund) { reg.ship() }\n}\nfun f(r: R, e: Ev) {\n (e as Refund).apply { println() }\n r.pay(e)\n}".into(), vec!["f -> R.pay"]),
        // Of two types of a library, the one of that name; with neither known it stays open.
        (format!("{pay}fun f(q: Q, id: BigDecimal) {{ q.load(id) }}"), vec!["f -> P.load"]),
        (format!("{pay}fun f(q: Q, c: Cli) {{ q.load(c.id()) }}"), vec!["f -> P.load ?", "f -> Q.load ?"]),
        (format!("{pay}fun f(p: P) {{ p.scale(1.5f) }}"), vec!["f -> P.scale"]),
        // An override does not repeat the default.
        (format!("{repo}fun f(r: Repo) {{ r.save(1) }}"), vec!["f -> Db.save"]),
        (format!("{repo}fun f(d: Db) {{ d.save(1) }}"), vec!["f -> Db.save"]),
        // The narrower of two overloads, also where the class it extends has it.
        (
            "open class P {\n fun pay(e: Refund) { reg.ship() }\n}\nclass Q : P() {\n fun pay(e: Ev) { reg.ship() }\n}\nfun f(q: Q) { q.pay(Refund()) }".into(),
            vec!["f -> P.pay"],
        ),
        // A class nested in the one it extends has its short name in both.
        (
            "abstract class Job {\n class Command\n abstract fun run(c: Command)\n}\nclass Pay : Job() {\n override fun run(c: Command) { reg.ship() }\n}\nfun f(j: Job, c: Job.Command) { j.run(c) }".into(),
            vec!["f -> Pay.run"],
        ),
        // A companion's `super` is what the companion extends.
        (
            format!("{bases}class S : Other() {{\n companion object : Base1() {{\n override fun put() {{ super.put() }}\n }}\n}}"),
            vec!["S.put -> Base1.put"],
        ),
        // What is added counts too.
        ("fun f() { listOf(Hd()).plus(Aud()).forEach { it.handle() } }".into(), vec!["f -> Aud.handle ?", "f -> Hd.handle ?"]),
        ("fun f(i: Int) { listOf(Hd()).getOrElse(i) { Aud() }.handle() }".into(), vec!["f -> Aud.handle ?", "f -> Hd.handle ?"]),
        // Too many branches: the function of the class they share.
        (
            "open class Z {\n open fun go() { reg.ship() }\n}\nclass A : Z() {\n override fun go() { reg.ship() }\n}\nclass B : Z() {\n override fun go() { reg.ship() }\n}\n\
             class C : Z() {\n override fun go() { reg.ship() }\n}\nclass D : Z() {\n override fun go() { reg.ship() }\n}\n\
             fun f(x: Int) {\n val z = when (x) {\n 1 -> A()\n 2 -> B()\n 3 -> C()\n else -> D()\n }\n z.go()\n}".into(),
            vec!["f -> Z.go ?"],
        ),
        // `super` is about the class around it, not the object of a lambda.
        (
            format!("{bases}class Child : Base1() {{\n override fun put() {{\n Thing().apply {{ super.put() }}\n }}\n}}\nfun f(c: Child) {{ c.put() }}"),
            vec!["Child.put -> Base1.put", "f -> Child.put"],
        ),
        (format!("{sides}class K : I, J {{\n override fun go() {{ super<J>.go() }}\n}}"), vec!["K.go -> J.go"]),
        // What a variable starts with is not all it can hold.
        ("fun f() {\n val h = Hd()\n h.handle()\n}".into(), vec!["f -> Hd.handle"]),
        ("fun f() {\n var h = Hd()\n h.handle()\n}".into(), vec!["f -> Aud.handle ?", "f -> Hd.handle ?"]),
        ("fun f() { mutableListOf(Hd()).forEach { it.handle() } }".into(), vec!["f -> Aud.handle ?", "f -> Hd.handle ?"]),
        // Branches give the classes they name, not every one of the interface.
        (
            "interface Z {\n fun go()\n}\nclass A : Z {\n override fun go() { reg.ship() }\n}\nclass B : Z {\n override fun go() { reg.ship() }\n}\nclass C : Z {\n override fun go() { reg.ship() }\n}\nfun f(x: Boolean) {\n val z = if (x) A() else B()\n z.go()\n}".into(),
            vec!["f -> A.go ?", "f -> B.go ?"],
        ),
        // The extension of the nearest type, also where a library's function of the name is imported.
        ("fun Hd.tag() { reg.ship() }\nfun Aud.tag() { reg.ship() }\nfun f(a: Aud) { a.tag() }".into(), vec!["f -> Aud.tag"]),
        ("fun Hd.map() { reg.ship() }\nfun f(h: Hd) { h.map() }".into(), vec!["f -> Hd.map"]),
        // A failure is not a value.
        ("fun f(m: Mono<Aud>) { m.doOnError { it.handle() }\n m.mapError { it.handle() } }".into(), vec![]),
        ("fun f(m: Mono<Aud>) { m.doOnNext { it.handle() } }".into(), vec!["f -> Aud.handle"]),
        // The only constructor takes nothing.
        ("class Job {\n constructor() { reg.ship() }\n}\nfun f() { Job() }".into(), vec!["f -> Job.new Job"]),
        // Two objects of one interface in a function.
        (
            "interface Z {\n fun go()\n}\nfun f() {\n val a = object : Z {\n override fun go() { reg.ship() }\n }\n val b = object : Z {\n override fun go() { println() }\n }\n b.go()\n}".into(),
            vec![],
        ),
    ] {
        assert_eq!(app(&body), expected, "{body}");
    }
}

#[test]
fn kotlin_functions_of_one_name_are_told_apart() {
    let app = |body: &str| kotlin_calls(&[("src/Order.kt", KOTLIN_ORDER), ("src/App.kt", &format!("package shop\nimport shop.model.*\n{body}"))]);
    // Only one of the functions called `go` writes, and it is not the one called.
    let other = [
        "class A {\n class H { fun go() { println() } }\n}\nclass B(val o: Order) {\n inner class H { fun go() { o.status = St.PAID } }\n}\nfun f(h: A.H) { h.go() }",
        "fun User.go() { println() }\nfun Order.go() { status = St.PAID }\nfun f(u: User) { u.go() }",
        "class C(val o: Order) { fun go() { println() }\n fun make() = object : Runnable {\n override fun go() { o.status = St.PAID }\n } }\nfun f(c: C) { c.go() }",
        "class C(val o: Order) { fun go() { println() }\n fun make() { fun go() { o.status = St.PAID } } }\nfun f(c: C) { c.go() }",
    ];
    for body in other {
        assert_eq!(app(body), Vec::<String>::new(), "{body}");
    }
    let go = "fun go() { Order(St.NEW, 1).status = St.PAID }\n";
    let reg = "val reg = Order(St.NEW, 1)\nfun go() { reg.ship() }\n";
    for (body, expected) in [
        // No instance of the class around a companion or nested class.
        ("class C { fun go() { reg.ship() }\n companion object {\n fun f() { go() }\n }\n}", vec!["C.f -> go"]),
        ("class C { fun go() { reg.ship() }\n class N {\n fun f() { go() }\n }\n}", vec!["C.N.f -> go"]),
        ("class C { fun go() { reg.ship() }\n inner class N {\n fun f() { go() }\n }\n}", vec!["C.N.f -> C.go"]),
        // A property that is called hides the function.
        ("class C(private val go: () -> Unit) { fun f() { go() } }", vec![]),
        // The library's collection is `this` here.
        ("class C { fun add(o: Order) { o.ship() }\n fun f(o: Order) = buildList { add(o) } }", vec![]),
        // A function of an open class may be replaced; `super` names the one it replaces.
        (
            "open class P { open fun put(o: Order) { println() } }\nclass Q : P() { override fun put(o: Order) { super.put(o)\n o.ship() } }\nfun f(p: P, o: Order) { p.put(o) }\nfun g(o: Order) { P().put(o) }",
            vec!["f -> Q.put ?"],
        ),
        // The class comes before the interface.
        (
            "interface I { fun put(o: Order) { println() } }\nopen class P : I { override fun put(o: Order) { o.ship() } }\nclass X : I, P()\nfun f(x: X, o: Order) { x.put(o) }",
            vec!["f -> P.put"],
        ),
        // Another library's class may have the function itself.
        ("class C : Base() { fun f() { go() } }", vec!["C.f -> go ?"]),
        // The surest of several calls counts.
        ("class C(val lib: Lib) { fun f() { with(lib.x()) { go() }\n go() } }", vec!["C.f -> go"]),
    ] {
        let found = app(&format!("{reg}{body}"));
        let found: Vec<&str> = found.iter().map(String::as_str).filter(|c| !c.contains("-> Order.ship")).collect();
        assert_eq!(found, expected, "{body}");
    }
    // An import of a library hides the function of the package.
    let import = format!("package shop\nimport lib.go\nimport shop.model.*\n{go}fun f() {{ go() }}");
    assert_eq!(kotlin_calls(&[("src/Order.kt", KOTLIN_ORDER), ("src/App.kt", &import)]), Vec::<String>::new());
}

/// "METHOD url confidence" of each HTTP request of a set of files, sorted.
fn requested(files: &[(&str, &str)]) -> Vec<String> {
    let g = index_sources(files, &[]).unwrap();
    let requests = g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests);
    let mut all: Vec<String> =
        requests.map(|e| format!("{} {:?}", e.to.trim_start_matches("endpoint:http:"), e.provenance.confidence).to_lowercase()).collect();
    all.sort();
    all
}

#[test]
fn angular_clients_are_known_by_their_type() {
    let base = r#"
      import { HttpClient } from '@angular/common/http';
      export abstract class Base { constructor(protected http: HttpClient) {} }
    "#;
    let code = r#"
      import { HttpClient as Client, HttpRequest } from '@angular/common/http';
      import { inject } from '@angular/core';
      import { Base } from './base';
      import { HttpClient } from './own-client';
      class A {
        constructor(private http: Client, private cache: Map<string, string>, plain: Client) {}
        a() { return this.http.get<Book[]>('/a').pipe(map(x => this.http.post('/a2', x))); }
        no() { this.cache.get('/no'); this.missing.get('/no'); }
      }
      class B {
        private readonly api = inject(Client);
        b() { return this.api.delete('/b'); }
        c() { return this.api.request('PUT', '/c'); }
        d() { const request = new HttpRequest('POST', '/d', {}); return this.api.request(request); }
        e() { return this.api.jsonp('/e', 'callback'); }
      }
      class C extends Base { f() { return this.http.head('/f'); } }
      class D { constructor(private http: HttpClient) {} no() { this.http.get('/no'); } }
      function load(http: Client) { const again = http; return again.patch('/g', {}); }
      function own() { return { http: new Map(), no() { return this.http.get('/no'); } }; }
    "#;
    let found = requested(&[("base.ts", base), ("own-client.ts", "export class HttpClient { get(k: string) {} }"), ("app.ts", code)]);
    let expected = ["delete /b high", "get /a high", "get /e high", "head /f high", "patch /g high", "post /a2 high", "post /d high", "put /c high"];
    assert_eq!(found, expected);
}

#[test]
fn angular_urls_follow_members_imports_and_short_functions() {
    let files = [
        ("src/environments/environment.ts", "export const environment = { apiUrl: 'https://api.example.com', nested: { v: 'v2' } };"),
        (
            "src/app/constants.ts",
            "export const ROOT = '/api';\nexport enum Path { Books = '/books' }\nexport class Api { static readonly USERS = ROOT + '/users'; }",
        ),
        ("src/app/index.ts", "export * from './constants';\nexport { bookUrl as urlOf } from './urls';"),
        ("src/app/urls.ts", "export const bookUrl = (id: string) => `/api/books/${id}`;"),
        (
            "src/app/book.service.ts",
            r#"
      import { HttpClient } from '@angular/common/http';
      import { environment } from '@env/environment';
      import { ROOT, Path, Api, urlOf } from './index';
      export class BookService {
        private base = `${ROOT}/books`;
        private late: string;
        private set: string;
        private changed = '/changed';
        loop = this.loop + '/x';
        constructor(private http: HttpClient) { this.set = this.base + '/set'; }
        get url() { return this.base + '/getter'; }
        one(id: string) { return `${this.base}/${id}`; }
        change() { this.changed = '/other'; }
        a() { return this.http.get(this.base); }
        b() { return this.http.get(environment.apiUrl + Path.Books + '/' + environment.nested.v); }
        c() { return this.http.get(Api.USERS); }
        d() { return this.http.get(this.set); }
        e() { return this.http.get(this.url); }
        f(id: string) { return this.http.put(this.one(id), {}); }
        g(id: string) { return this.http.delete(urlOf(id)); }
        h() { return this.http.get([ROOT, 'join'].join('/')); }
        i() { return this.http.get(this.changed); }
        j() { return this.http.get(this.loop); }
        k(all: boolean) { let url = '/api/k'; if (all) { url += '?all=true'; } return this.http.get(url); }
        l(all: boolean) { let url = '/api/l'; if (all) { url += '/all'; } return this.http.post(url, {}); }
      }
    "#,
        ),
    ];
    let expected = [
        "delete /api/books/{id} medium",
        "get /api/books high",
        "get /api/books/getter high",
        "get /api/books/set high",
        "get /api/join high",
        "get /api/k high",
        "get /api/users high",
        // The file behind `@env` is found by the end of its path.
        "get https://api.example.com/books/v2 medium",
        "get {?} low",
        "get {?}/x/x medium",
        "post {?} low",
        "put /api/books/{id} medium",
    ];
    assert_eq!(requested(&files), expected);
}

#[test]
fn angular_wrappers_are_read_at_their_callers() {
    let api = r#"
      import { HttpClient } from '@angular/common/http';
      export class ApiService {
        constructor(private http: HttpClient) {}
        get(path: string) { return this.http.get('/api' + path); }
      }
    "#;
    let page = r#"
      import { Component, inject } from '@angular/core';
      import { ApiService } from './api.service';
      export class Page {
        private api = inject(ApiService);
        books() { return this.api.get('/books'); }
        users() { return this.api.get('/users'); }
      }
    "#;
    let g = index_sources(&[("api.service.ts", api), ("page.ts", page)], &[]).unwrap();
    let mut found: Vec<_> = g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).map(|e| (e.from.as_str(), e.to.as_str())).collect();
    found.sort();
    assert_eq!(found, [("fn:page.ts:Page.books", "endpoint:http:GET /api/books"), ("fn:page.ts:Page.users", "endpoint:http:GET /api/users")]);
}

#[test]
fn partly_known_client_paths_link_to_the_route_they_can_only_be() {
    let server = r#"
      import express from 'express';
      const app = express();
      app.get('/api/books', a);
      app.get('/api/books/latest', b);
      app.get('/api/books/:id', c);
      app.get('/api/reports', d);
      app.post('/api/customers/devices/:name', e);
    "#;
    let client = r#"
      import { HttpClient } from '@angular/common/http';
      declare const ROOT: string;
      export class Client {
        constructor(private http: HttpClient) {}
        a(page: Page) { return this.http.get(`/api/books${page.toQuery()}`); }
        b(page: Page, sort: string) { return this.http.get(`/api/books${page.toQuery()}&sort=${sort}`); }
        c(id: string) { return this.http.get(`/api/books/${id}`); }
        d() { return this.http.get(`${ROOT}api/reports`); }
        e(rest: Rest) { return this.http.get(`/api/report${rest.toPath()}`); }
        f(id: string) { return this.http.post(`/api/customers/${id}/edges`, {}); }
      }
    "#;
    let g = index_sources(&[("server.ts", server), ("client.ts", client)], &[]).unwrap();
    let to = |name: &str| {
        let from = format!("fn:client.ts:Client.{name}");
        g.edges
            .iter()
            .find(|e| e.kind == marco_graph::EdgeKind::Requests && e.from == from)
            .map(|e| e.to.trim_start_matches("endpoint:http:"))
            .unwrap()
    };
    assert_eq!(to("a"), "GET /api/books");
    assert_eq!(to("b"), "GET /api/books");
    assert_eq!(to("c"), "GET /api/books/:id");
    assert_eq!(to("d"), "GET /api/reports");
    // `report` is not the start of `reports`, and `edges` is not the name of a device.
    assert_eq!(to("e"), "GET /api/report{?}");
    assert_eq!(to("f"), "POST /api/customers/{id}/edges");
}

#[test]
fn angular_values_that_may_be_another_are_not_stated() {
    let code = r#"
      import { HttpClient } from '@angular/common/http';
      import { url, env } from './values';
      class Base {
        protected resource = '';
        constructor(protected http: HttpClient) {}
        path() { return '/base'; }
        a() { return this.http.get(`/a/${this.resource}`); }
        b() { return this.http.get('/b' + this.path()); }
      }
      class Books extends Base {
        protected override resource = 'books';
        override path() { return '/books'; }
        c() { return this.http.get('/c/' + this.resource); }
      }
      class Page {
        private one = '/one';
        private two = '/two';
        constructor(private http: HttpClient) {}
        set(u: string) { [this.one] = [u]; this['two'] = u; }
        d(list: string[]) { for (const url of list) { this.http.get('/d' + url); } }
        e(o: any) { const { url } = o; return this.http.get('/e' + url); }
        f({ url }: any) { return this.http.get('/f' + url); }
        g() { try { run(); } catch (url) { this.http.get('/g' + url); } }
        h() { return this.http.get('/h' + this.one + this.two); }
        i() { return this.http.get('/i' + env.api); }
        j() { return this.http.get('/j' + url); }
        k(path: string) { path = '/k' + path; return this.http.get(path); }
        l() { return this.k('/fixed'); }
        m(o: any, http: HttpClient) { { const { http } = o; http.get('/no'); } }
      }
    "#;
    let values = "export const url = '/imported';\nexport const env = { api: '/first' };\nenv.api = '/second';";
    let found = requested(&[("app.ts", code), ("values.ts", values)]);
    let expected = [
        "get /a/{this.resource} medium",
        "get /b{?} medium",
        "get /c/books high",
        "get /d{?} medium",
        "get /e{?} medium",
        "get /f{?} medium",
        "get /g{?} medium",
        "get /h{?}{?} medium",
        "get /i{?} medium",
        "get /j/imported high",
        "get {?} low",
    ];
    assert_eq!(found, expected);
}

#[test]
fn angular_calls_through_an_import_alias_are_medium() {
    let service = |root: &str| {
        format!(
            "import {{ HttpClient }} from '@angular/common/http';\nexport class Api{root} {{\n  constructor(private http: HttpClient) {{}}\n  \
             get(path: string) {{ return this.http.get('/{root}/' + path); }}\n}}\n"
        )
    };
    let page = r#"
      import { inject } from '@angular/core';
      import { HttpClient } from '@angular/common/http';
      import { ApiA } from '@app/a';
      import { ApiB } from '@app/b-index';
      import { Verb } from '@app/verbs';
      class Page {
        private a = inject(ApiA);
        private b = inject(ApiB);
        private http = inject(HttpClient);
        one() { return this.a.get('one'); }
        two() { return this.b.get('two'); }
        three() { return this.http.request(Verb.Remove, '/three'); }
      }
    "#;
    let (a, b) = (service("A"), service("B"));
    let files = [("src/a.ts", a.as_str()), ("src/b-index.ts", &b), ("src/verbs.ts", "export enum Verb { Remove = 'DELETE' }"), ("src/page.ts", page)];
    assert_eq!(requested(&files), ["delete /three medium", "get /a/one medium", "get /b/two medium"]);
}

#[test]
fn a_query_built_from_itself_ends() {
    let added = "url += '&n=' + url.length;\n".repeat(14);
    let code = format!(
        "import {{ HttpClient }} from '@angular/common/http';\nclass A {{ constructor(private http: HttpClient) {{}}\n\
         a() {{ let url = '/a';\n{added} return this.http.get(url); }} }}"
    );
    assert_eq!(requested(&[("a.ts", &code)]), ["get /a high"]);
}

#[test]
fn unknown_client_segments_fit_routes_whose_words_are_in_the_same_places() {
    let routes = [
        "/api/v1/users/:id",
        "/api/orders/:id/status",
        "/shop/:sid/items/special",
        "/files/:name/export.csv",
        "/api/items/user-profile",
        "/:tenant/api/things",
    ];
    let server: String = routes.iter().map(|r| format!("app.get('{r}', h);\n")).collect();
    let server = format!("import express from 'express';\nconst app = express();\n{server}");
    let linked = |url: &str| {
        let client = format!("export function load(v) {{ return fetch(`{url}`); }}");
        let g = index_sources(&[("server.ts", &server), ("client.ts", &client)], &[]).unwrap();
        g.edges.iter().find(|e| e.kind == marco_graph::EdgeKind::Requests).unwrap().to.trim_start_matches("endpoint:http:GET ").to_string()
    };
    assert_eq!(linked("/api/${v}/users/42"), "/api/v1/users/:id");
    assert_eq!(linked("/api/${v}/users/me"), "/api/v1/users/:id");
    assert_eq!(linked("/api/${v}/7/status"), "/api/orders/:id/status");
    assert_eq!(linked("/shop/12/${v}/special"), "/shop/:sid/items/special");
    assert_eq!(linked("/files/abc/export.${v}"), "/files/:name/export.csv");
    assert_eq!(linked("/api/items/user-${v}"), "/api/items/user-profile");
    assert_eq!(linked("${v}-svc/api/things"), "{v}-svc/api/things");
}

#[test]
fn angular_members_keep_their_value_when_something_in_them_is_set() {
    let auth = r#"
      import { HttpClient } from '@angular/common/http';
      export class Auth {
        url = '/api';
        other = '/other';
        constructor(private http: HttpClient) {}
        get(path: string) { return this.http.get('/api/' + path); }
        put(p: string) { ({ p } = { p: '/x' }); return this.http.put('/api/' + p, {}); }
        q() { return this.put('fixed'); }
      }
    "#;
    let code = r#"
      import { HttpClient } from '@angular/common/http';
      import { inject } from '@angular/core';
      import * as base from './auth';
      import { Auth } from './auth';
      const key = '/key';
      class Page {
        auth = inject(Auth);
        http = inject(HttpClient);
        own = '/own';
        init(u: string) { this.auth.redirectUrl = u; this.http.tag = 1; this.cache[this.own] = u; }
        b() { return this.auth.get('b'); }
        c() { return this.http.get(this.own); }
        d({ page = key }: any) { return this.http.get('/d' + key); }
      }
      class Child extends
        base.Auth { override other = '/child'; e() { return this.http.get(this.url + '/e'); } }
    "#;
    // No import of Angular here, still a caller.
    let store = r#"
      import { Auth } from './auth';
      export class Store { constructor(private auth: Auth) {} load() { return this.auth.get('store'); } }
    "#;
    let expected = ["get /api/b high", "get /api/e high", "get /api/store high", "get /d/key high", "get /own high", "put /api/{?} medium"];
    assert_eq!(requested(&[("auth.ts", auth), ("page.ts", code), ("store.ts", store)]), expected);
}

#[test]
fn queries_built_from_each_other_end() {
    let n = 12;
    let declared: String = (0..n).map(|i| format!("let v{i} = '/api';\n")).collect();
    let added: String =
        (0..n).map(|i| format!("v{i} += '?';\n") + &(0..n).filter(|j| *j != i).map(|j| format!("v{i} += v{j};\n")).collect::<String>()).collect();
    let code = format!(
        "import {{ HttpClient }} from '@angular/common/http';\nclass A {{ constructor(private http: HttpClient) {{}}\n\
         a() {{ {declared}{added} return this.http.get(v0); }} }}"
    );
    assert_eq!(requested(&[("a.ts", &code)]), ["get /api high"]);
}

#[test]
fn urls_of_fetch_and_axios_follow_imported_constants() {
    let files = [
        (
            "web/src/config.ts",
            r#"
export const API_URL = process.env.API_URL || "http://localhost:3000";
export const BOOKS = "/api/books";
export const ENDPOINTS = { shelf: { all: "/api/shelves" }, "loans": `${BOOKS}/loans` } as const;
export const FROZEN = Object.freeze({ users: "/api/users" });
export enum Path { Login = "/api/login" }
export const bookUrl = (id: string) => `${BOOKS}/${id}`;
export default { root: "/api/root" };
export let changing = "/api/changing";
export const settings = { url: "/api/first" };
settings.url = "/api/second";
"#,
        ),
        ("web/src/api/index.ts", "export * from '../config';\nexport { BOOKS as Library } from '../config';\n"),
        ("web/src/plain.js", "export const PLAIN = '/api/plain';\n"),
        (
            "web/src/calls.ts",
            r#"
import axios from "axios";
import config, { API_URL, BOOKS, ENDPOINTS, FROZEN, Path, bookUrl, changing, settings } from "./config.js";
import * as all from "./config";
import { Library } from "./api";
import { PLAIN } from "@/plain";
import { REMOTE } from "@acme/plain";
import { MISSING } from "./missing";
const client = axios.create({ baseURL: API_URL });
export function a() { fetch(BOOKS); }
export function b() { fetch(`${API_URL}/b`); }
export function c() { axios.post(ENDPOINTS.shelf.all, {}); }
export function d() { axios({ url: ENDPOINTS.loans, method: "put" }); }
export function e() { fetch(FROZEN.users); }
export function f() { fetch(Path.Login, { method: "POST" }); }
export function g(id: string) { fetch(bookUrl(id)); }
export function h() { fetch(config.root); }
export function i() { fetch(all.BOOKS + "/i"); }
export function j() { fetch(Library + "/j"); }
export function k() { client.get("/k"); }
export function l() { fetch(PLAIN); }
export function m() { fetch(`${changing}/m`); }
export function n() { fetch(`${settings.url}/n`); }
export function o() { fetch(`${MISSING}/o`); }
export function p() { fetch(`${REMOTE}/p`); }
export function q(BOOKS: string) { fetch(`${BOOKS}/q`); }
export function r(page: any) { const { BOOKS } = page; fetch(`${BOOKS}/r`); }
"#,
        ),
        ("web/src/base.ts", "export default process.env.API_URL + '/v1';\n"),
        (
            "web/src/more.ts",
            "import base from './base';\nimport * as all from './config';\nexport function t() { fetch(`${base}/t`); }\nexport function u() { fetch(all.ENDPOINTS.shelf.all); }\nexport function v(all: any) { fetch(`${all.BOOKS}/v`); }\n",
        ),
        // A wrapper in another file, whose callers name the URL by a constant.
        ("web/src/http.ts", "import { API_URL } from './config';\nexport const send = (path: string) => fetch(`${API_URL}${path}`);\n"),
        ("web/src/use.ts", "import { send } from './http';\nimport { BOOKS } from './config';\nexport function s() { send(BOOKS); }\n"),
    ];
    let g = index_sources(&files, &["axios", "@acme/plain"]).unwrap();
    let got: std::collections::BTreeMap<String, (String, Confidence)> = g
        .edges
        .iter()
        .filter(|e| e.kind == marco_graph::EdgeKind::Requests)
        .map(|e| (e.from.rsplit([':', '#']).next().unwrap().to_string(), (e.to["endpoint:http:".len()..].to_string(), e.provenance.confidence)))
        .collect();
    const API: &str = "{env:API_URL=http://localhost:3000}";
    use Confidence::{High, Medium};
    for (from, want, confidence) in [
        ("a", "GET /api/books".to_string(), High),
        ("b", format!("GET {API}/b"), Medium),
        ("c", "POST /api/shelves".into(), High),
        ("d", "PUT /api/books/loans".into(), High),
        ("e", "GET /api/users".into(), High),
        ("f", "POST /api/login".into(), High),
        ("g", "GET /api/books/{id}".into(), Medium),
        ("h", "GET /api/root".into(), High),
        ("i", "GET /api/books/i".into(), High),
        ("j", "GET /api/books/j".into(), High),
        ("k", format!("GET {API}/k"), Medium),
        // The alias is a guess.
        ("l", "GET /api/plain".into(), Medium),
        // Not known: it may change, is not in the project, or is another name.
        ("m", "GET {changing}/m".into(), Medium),
        ("n", "GET {settings.url}/n".into(), Medium),
        ("o", "GET {MISSING}/o".into(), Medium),
        ("p", "GET {REMOTE}/p".into(), Medium),
        ("q", "GET {BOOKS}/q".into(), Medium),
        ("r", "GET {BOOKS}/r".into(), Medium),
        ("s", format!("GET {API}/api/books"), Medium),
        ("t", "GET {env:API_URL}/v1/t".into(), Medium),
        ("u", "GET /api/shelves".into(), High),
        ("v", "GET {all.BOOKS}/v".into(), Medium),
    ] {
        assert_eq!(got.get(from), Some(&(want, confidence)), "{from}: {got:#?}");
    }
}

#[test]
fn a_call_by_an_imported_constant_links_to_its_route() {
    let files = [
        ("api/server.ts", "import express from 'express';\nconst app = express();\napp.get('/api/books/:id', (req, res) => { res.json({}); });\n"),
        ("web/paths.ts", "export const BOOKS = '/api/books';\n"),
        ("web/page.ts", "import { BOOKS } from './paths';\nexport function open(id: string) { return fetch(`${BOOKS}/${id}`); }\n"),
    ];
    let g = index_sources(&files, &["express"]).unwrap();
    let call = g.edges.iter().find(|e| e.kind == marco_graph::EdgeKind::Requests).unwrap();
    assert_eq!(call.to, "endpoint:http:GET /api/books/:id");
}

#[test]
fn a_next_base_path_is_no_part_of_a_route() {
    let files = [
        ("docs/next.config.mjs", "const config = { basePath: '/docs', reactStrictMode: true };\nexport default config;\n"),
        ("docs/lib/base-path.ts", "export const basePath = '/docs';\n"),
        ("docs/app/api/search/route.ts", "export async function GET() { return Response.json({}); }\n"),
        (
            "docs/components/search.ts",
            "import { basePath } from '../lib/base-path';\nexport function a(q: string) { return fetch(`${basePath}/api/search?q=${q}`); }\n\
             export function b() { return fetch('/docs/api/search'); }\nexport function c() { return fetch('/docsearch'); }\n",
        ),
        ("other/x.ts", "export function d() { return fetch('/docs/other'); }\n"),
    ];
    let g = index_sources(&files, &["next"]).unwrap();
    let mut to: Vec<&str> = g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).map(|e| e.to.as_str()).collect();
    to.sort();
    let route = "endpoint:http:GET /api/search";
    assert_eq!(to, [route, route, "endpoint:http:GET /docs/other", "endpoint:http:GET /docsearch"]);
    assert!(g.edges.iter().any(|e| e.kind == marco_graph::EdgeKind::Serves && e.from == route));
}

#[test]
fn a_counter_in_a_url_and_a_name_lost_in_a_wrapper_stay_unknown() {
    let code = r#"
export async function pages() { let page = 1; while (true) { await fetch(`/api/all?page=${page}`); page++; } }
const send = (name: string) => fetch(`/api/${encodeURIComponent(name)}`);
export function one(id: string) { return send(`one/${id}`); }
const list = (name: string) => fetch(`/list?name=${encodeURIComponent(name)}`);
export function two() { return list("two"); }
"#;
    let g = index_sources(&[("a.ts", code)], &[]).unwrap();
    let requests = g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests);
    let mut found: Vec<String> = requests.map(|e| format!("{} {}", e.from.rsplit(':').next().unwrap(), &e.to["endpoint:http:".len()..])).collect();
    found.sort();
    // A caller that passes a known text is shown, though the URL does not tell it.
    assert_eq!(found, ["pages GET /api/all?page={page}", "send GET /api/{?}", "two GET /list?name={?}"]);
}

/// Each request as `function METHOD url confidence`.
fn calls_of(files: &[(&str, &str)], npm: &[&str]) -> Vec<String> {
    let g = index_sources(files, npm).unwrap();
    let requests = g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests);
    let mut found: Vec<String> = requests
        .map(|e| {
            let from = e.from.rsplit([':', '.']).next().unwrap();
            let url = e.to.strip_prefix("endpoint:http:").unwrap_or(&e.to);
            format!("{from} {url} {}", format!("{:?}", e.provenance.confidence).to_lowercase())
        })
        .collect();
    found.sort();
    found
}

#[test]
fn an_object_that_is_changed_somewhere_is_not_stated() {
    let config = r#"
export const a = { url: "/first", deep: { url: "/first" } };
export const b = { url: "/first" };
export const c = { url: "/first" };
export const d = { url: "/first", set(u: string) { this.url = u; } };
export const e = { url: "/first" };
export const f = { url: "/first", other: "/other" };
export const g = { deep: { url: "/first" } };
const h = { url: "/first" };
export default h;
export const same = { url: "/same" };
class Api { base = "/v1"; users() { return fetch(this.base + "/users"); } }
class Fixed { base = "/v1"; items() { return fetch(this.base + "/items"); } }
export const api = new Api();
export const fixed = new Fixed();
"#;
    let boot = r#"
import h, { a, b as renamed, c, e, f, api } from "./config";
import * as all from "./config";
export async function boot(u: string, r: any, k: string) {
  a.url = u; renamed.url = u; Object.assign(c, await r.json()); e[k] = u; f.url = u; all.g.deep = r; h.url = u; api.base = u;
  const same = { url: "" }; same.url = u;
}
"#;
    let calls = r#"
import h, { a, b, c, d, e, f, g, same } from "./config";
export function fa() { fetch(`${a.url}/x`); }
export function fa2() { fetch(`${a.deep.url}/x`); }
export function fb() { fetch(`${b.url}/x`); }
export function fc() { fetch(`${c.url}/x`); }
export function fd() { fetch(`${d.url}/x`); }
export function fe() { fetch(`${e.url}/x`); }
export function ff() { fetch(`${f.url}${f.other}`); }
export function fg() { fetch(`${g.deep.url}/x`); }
export function fh() { fetch(`${h.url}/x`); }
export function fs() { fetch(`${same.url}/x`); }
"#;
    let found = calls_of(&[("config.ts", config), ("boot.ts", boot), ("calls.ts", calls)], &[]);
    let expected = [
        "fa GET {a.url}/x medium",
        "fa2 GET /first/x high",
        "fb GET {b.url}/x medium",
        "fc GET {c.url}/x medium",
        "fd GET {d.url}/x medium",
        "fe GET {e.url}/x medium",
        "ff GET {f.url}/other medium",
        "fg GET {g.deep.url}/x medium",
        "fh GET {h.url}/x medium",
        "fs GET /same/x high",
        "items GET /v1/items high",
        "users GET {?}/users medium",
    ];
    assert_eq!(found, expected);
}

#[test]
fn import_paths_stay_in_their_package() {
    let files = [
        ("package.json", "{}"),
        ("apps/web/package.json", r#"{ "name": "web", "dependencies": { "@acme/shared": "workspace:*" } }"#),
        ("apps/admin/package.json", r#"{ "name": "admin" }"#),
        ("packages/shared/package.json", r#"{ "name": "@acme/shared" }"#),
        ("packages/shared/src/index.ts", "export const SHARED = '/api/shared';\n"),
        ("packages/shared/src/routes.ts", "export const USERS = '/api/users';\n"),
        ("apps/web/lib/constants/index.ts", "export * from './api';\n"),
        ("apps/web/lib/constants/api.ts", "export const API = '/api/web';\n"),
        ("apps/admin/lib/constants/index.ts", "export const API = '/api/admin';\n"),
        ("apps/admin/config.ts", "export const ONLY = '/api/only';\n"),
        (
            "apps/web/a.ts",
            "import { API } from '@/lib/constants';\nimport { ONLY } from '@/config';\nimport { SHARED } from '@acme/shared';\n\
             import { USERS } from '@acme/shared/src/routes';\nexport function a() { fetch(`${API}/x`); }\nexport function b() { fetch(`${ONLY}/x`); }\n\
             export function c() { fetch(SHARED); }\nexport function d() { fetch(USERS); }\n",
        ),
    ];
    let expected = ["a GET /api/web/x medium", "b GET {ONLY}/x medium", "c GET /api/shared medium", "d GET /api/users medium"];
    assert_eq!(calls_of(&files, &["@acme/shared"]), expected);
}

#[test]
fn a_base_path_is_of_its_app_only() {
    let billing = "export function a() { fetch('/app/invoices'); }\n";
    let files = [
        ("package.json", "{}"),
        ("next.config.js", "module.exports = { basePath: '/app' };\n"),
        ("lib/x.ts", "export function b() { fetch('/app/own'); }\n"),
        ("services/billing/package.json", "{}"),
        ("services/billing/client.ts", billing),
    ];
    assert_eq!(calls_of(&files, &["next"]), ["a GET /app/invoices high", "b GET {basePath}/own medium"]);
    let nested = [("next.config.js", "module.exports = { env: { basePath: '/app' } };\n"), ("client.ts", billing)];
    assert_eq!(calls_of(&nested, &["next"]), ["a GET /app/invoices high"]);
}

#[test]
fn names_of_fetch_that_may_be_another_are_not_stated() {
    let base = "export class Base { url = '/api/base'; load() { return fetch(this.url); } }\nexport const path = '/api/imported';\n\
                export const join = (a: string, b: string) => a + b;\n";
    let users = "import { Base } from './base';\nexport class Users extends Base { url = '/api/users'; }\n";
    let code = r#"
import { path, join } from './base';
export function a(...path: string[]) { fetch(`${path}/x`); }
export function b(x: any) { fetch(join(x.host(), x.path())); }
export function c(x: any) { let url = '/c'; for (url in x) {} fetch(url); }
export function d(x: any) { var url = '/d'; if (x) { var url = '/d2'; } fetch(url); }
export function e(x: any) { let url = '/e'; if (x) { url += '?all=1'; } fetch(url); }
"#;
    let found = calls_of(&[("base.ts", base), ("users.tsx", users), ("code.ts", code)], &[]);
    let expected = ["a GET {path}/x medium", "b GET {?} low", "c GET {?} low", "d GET {?} low", "e GET /e high", "load GET {?} low"];
    assert_eq!(found, expected);
}

#[test]
fn an_object_changed_under_another_name_is_not_stated() {
    let config = r#"
export const a = { url: "/first" };
export const b = { url: "/first" };
export const c = { deep: { url: "/first" } };
export const d = { deep: { url: "/first" }, set(u: string) { this.deep.url = u; } };
export const e = { url: "/first", set(o: any) { Object.assign(this, o); } };
export const f = { url: "/first" };
export const g = { url: "/first" };
export const i = { url: "/same" };
export class H { static url = "/first"; static set(u: string) { this.url = u; } }
export class J { static url = "/first"; }
export class K { url = "/first"; load() { return fetch(this.url); } }
export class L { url = "/same"; load() { return fetch(this.url); } }
export const k = new K();
"#;
    let boot = r#"
import { a, b, c, i, J, k } from "./config";
const other = a;
function set(o: any, u: string) { o.url = u; }
function look(o: any, l: any) { l.url = "/x"; return o.url; }
export async function boot(u: string) {
  other.url = u; set(b, u); look(i, {});
  const { deep } = c; deep.url = u;
  const { f } = await import("./config"); f.url = u;
  const j = J; j.url = u;
  const mine = k; mine.url = u;
}
"#;
    let old = "const { g } = require('./config');\ng.url = process.argv[2];\n";
    let calls = r#"
import { a, b, c, d, e, f, g, H, i, J } from "./config";
export function fa() { fetch(a.url); }
export function fb() { fetch(b.url); }
export function fc() { fetch(c.deep.url); }
export function fd() { fetch(d.deep.url); }
export function fe() { fetch(e.url); }
export function ff() { fetch(f.url); }
export function fg() { fetch(g.url); }
export function fh() { fetch(H.url); }
export function fi() { fetch(i.url); }
export function fj() { fetch(J.url); }
"#;
    let found = calls_of(&[("config.ts", config), ("boot.ts", boot), ("old.js", old), ("calls.ts", calls)], &[]);
    let mut expected: Vec<String> = ["fa", "fb", "fc", "fd", "fe", "ff", "fg", "fh", "fj", "load"].map(|f| format!("{f} GET {{?}} low")).into();
    expected.extend(["fi GET /same high".into(), "load GET /same high".into()]);
    expected.sort();
    assert_eq!(found, expected);
}

#[test]
fn a_package_of_the_project_is_the_file_its_manifest_names() {
    let files = [
        ("package.json", "{}"),
        (
            "packages/a/package.json",
            r#"{ "name": "@acme/a", "exports": { ".": { "types": "./dist/index.d.ts", "import": "./src/client.ts" }, "./*": "./src/parts/*.ts" } }"#,
        ),
        ("packages/a/src/client.ts", "export const A = '/a';\n"),
        ("packages/a/src/parts/users.ts", "export const USERS = '/users';\n"),
        ("packages/a/index.ts", "export const A = '/stale';\n"),
        ("packages/d/package.json", r#"{ "name": "@acme/d", "main": "dist/main.js" }"#),
        ("packages/d/src/index.ts", "export const D = '/index';\n"),
        ("packages/d/src/main.ts", "export const D = '/d';\n"),
        ("packages/b/package.json", r#"{ "name": "@acme/b" }"#),
        ("packages/b/index.ts", "export const B = '/one';\n"),
        ("packages/b/src/index.ts", "export const B = '/two';\n"),
        ("examples/c/package.json", r#"{ "name": "@acme/c" }"#),
        ("examples/c/index.ts", "export const C = '/example';\n"),
        ("packages/c/package.json", r#"{ "name": "@acme/c" }"#),
        ("packages/c/index.ts", "export const C = '/c';\n"),
        ("app/package.json", "{}"),
        (
            "app/a.ts",
            "import { A } from '@acme/a';\nimport { USERS } from '@acme/a/users';\nimport { B } from '@acme/b';\nimport { C } from '@acme/c';\nimport { D } from '@acme/d';\nexport function d() { fetch(D); }\n\
             export function a() { fetch(A); }\nexport function u() { fetch(USERS); }\nexport function b() { fetch(B); }\nexport function c() { fetch(C); }\n",
        ),
    ];
    assert_eq!(calls_of(&files, &[]), ["a GET /a medium", "b GET {?} low", "c GET {?} low", "d GET /d medium", "u GET /users medium"]);
}

#[test]
fn a_var_of_a_block_and_a_parent_by_another_name_are_seen() {
    let base = "export class Base { url = '/base'; load() { return fetch(this.url); } }\nexport class Two { url = '/two'; list() { return fetch(this.url); } }\n";
    let old = "const { Base } = require('./base');\nclass Sub extends Base { url = '/sub'; }\n";
    let two = "import * as all from './base';\nconst Parent = all.Two;\nexport class Sub extends Parent { url = '/sub'; }\n";
    let code = r#"
const B = "/b";
export function a(o: any) { for (var B of o) {} fetch(`${B}/a`); }
export function b(o: any) { if (o) { var B = o; } fetch(`${B}/b`); }
export function c(o: any) { if (o) { const B = o; } fetch(`${B}/c`); }
"#;
    let found = calls_of(&[("base.js", base), ("old.js", old), ("two.ts", two), ("code.ts", code)], &[]);
    let expected = ["a GET {B}/a medium", "b GET {B}/b medium", "c GET /b/c high", "list GET {?} low", "load GET {?} low"];
    assert_eq!(found, expected);
}

#[test]
fn files_that_export_all_of_each_other_end() {
    let mut files = vec![("index.ts".to_string(), (0..60).map(|i| format!("export * from './m{i}';\n")).collect::<String>())];
    files.extend((0..60).map(|i| (format!("m{i}.ts"), format!("export * from './index';\nexport const C{i} = '/c{i}';\n"))));
    files.push((
        "u.ts".into(),
        "import { NONE } from './index';\nimport { C59 } from './m0';\nexport function a() { fetch(NONE); }\nexport function b() { fetch(C59); }\n"
            .into(),
    ));
    let files: Vec<(&str, &str)> = files.iter().map(|(rel, text)| (rel.as_str(), text.as_str())).collect();
    assert_eq!(calls_of(&files, &[]), ["a GET {?} low", "b GET /c59 high"]);
}

#[test]
fn an_object_that_is_handed_on_and_changed_is_not_stated() {
    let object = ("c.ts", "export const c = { url: '/first' };\n");
    let read = ("u.ts", "import { c } from './c';\nexport function a() { fetch(c.url); }\n");
    let changes = [
        "class S { set(o: any) { o.url = '/x'; } }\nconst s = new S(); s.set(c);",
        "class H { static set(o: any) { o.url = '/x'; } }\nH.set(c);",
        "function set({ cfg }: any) { cfg.url = '/x'; }\nset({ cfg: c });",
        "export function set(o = c) { o.url = '/x'; }",
        "let x: any; x = c; x.url = '/x';",
        "function get() { return c; }\nget().url = '/x';",
        "delete c.url;",
        "for (c.url of ['/x']) {}",
        "Object.defineProperty(c, 'url', { value: '/x' });",
    ];
    for change in changes {
        let other = format!("import {{ c }} from './c';\n{change}\n");
        assert_eq!(calls_of(&[object, read, ("m.ts", &other)], &[]), ["a GET {?} low"], "{change}");
    }
    for all in ["export * as ns from './c';", "import * as ns from './c';\nexport { ns };"] {
        let files = [object, read, ("r.ts", all), ("m.ts", "import { ns } from './r';\nns.c.url = '/x';\n")];
        assert_eq!(calls_of(&files, &[]), ["a GET {?} low"], "{all}");
    }
    let fresh = "import { c } from './c';\nfunction copy() { return { ...c }; }\ncopy().url = '/x';\nclass S { set(o: any) { o.url = '/x'; } }\nnew S().set({});\n";
    assert_eq!(calls_of(&[object, read, ("m.ts", fresh)], &[]), ["a GET /first high"]);
}

#[test]
fn a_guessed_path_stays_a_guess_when_it_is_read_again() {
    let files = [
        ("src/lib/consts.ts", "export const U = '/u';\n"),
        ("src/barrel.ts", "export { U } from '@/lib/consts';\n"),
        ("src/a.ts", "import { U } from './barrel';\nexport function a() { fetch(U); }\nexport function b() { fetch(U); }\n"),
    ];
    assert_eq!(calls_of(&files, &[]), ["a GET /u medium", "b GET /u medium"]);
}

#[test]
fn an_axios_client_of_another_file_is_followed() {
    let client = r#"
import axios, { create } from "axios";
import { API } from "./config";
const settings = { baseURL: `${API}/settings`, method: "put" };
const instance = axios.create({ baseURL: API, timeout: 1000 });
export const users = axios.create({ baseURL: "/users" });
export const plain = axios.create();
export const set = axios.create(settings);
export const clients = { books: axios.create({ baseURL: "/books" }) };
export { users as people };
export default instance;
"#;
    let calls = r#"
import http, { users, people, plain, set, clients } from "./client";
import * as all from "./client";
import made from "./made";
import { again } from "./barrel";
export function a() { return http.get("/a"); }
export function b(id: string) { return users.delete(`/${id}`); }
export function c() { return people.post("c", {}); }
export function d() { return plain.get("/d"); }
export function e() { return set("/e"); }
export function f() { return clients.books.get("/f"); }
export function g() { return all.users.get("/g"); }
export function h() { return made.request({ url: "/h", method: "patch" }); }
export function i() { return again.get("https://other.test/i"); }
export function j() { return set({ url: "/j" }); }
export function k(users: Map<string, string>) { return users.get("/k"); }
export function l() { return users.get(""); }
"#;
    let files = [
        ("client.ts", client),
        ("config.ts", "export const API = '/api';\n"),
        ("made.ts", "import axios from 'axios';\nexport default axios.create({ baseURL: '/made' });\n"),
        ("barrel.ts", "export { users as again } from './client';\n"),
        ("calls.ts", calls),
    ];
    let expected = [
        "a GET /api/a high",
        "b DELETE /users/{id} medium",
        "c POST /users/c high",
        "d GET /d high",
        "e PUT /api/settings/e high",
        "f GET /books/f high",
        "g GET /users/g high",
        "h PATCH /made/h high",
        "i GET https://other.test/i high",
        "j PUT /api/settings/j high",
        "l GET /users high",
    ];
    assert_eq!(calls_of(&files, &["axios"]), expected);
}

#[test]
fn an_axios_client_with_unknown_settings_has_an_unknown_base() {
    let client = r#"
import axios from "axios";
import { more } from "./elsewhere";
export const a = axios.create({ baseURL: "/a" });
export const b = axios.create(more());
export const c = axios.create({ ...more() });
export const d = axios.create({ baseURL: window.config.url });
export let e = axios.create({ baseURL: "/e" });
export const f = axios.create();
export const g = { get: (path: string) => path };
"#;
    let boot = "import { a, f } from './client';\nexport function boot(u: string) { a.defaults.baseURL = u; f.defaults.baseURL = u; }\n";
    let calls = r#"
import { a, b, c, d, e, f, g } from "./client";
import http from "./http";
export function fa() { return a.get("/x"); }
export function fb() { return b.get("/x"); }
export function fc() { return c.get("/x"); }
export function fd(origin: any) { return d.get(`${origin()}/x`); }
export function fe() { return e.get("/x"); }
export function ff() { return f.get("/x"); }
export function fg() { return g.get("/x"); }
export function fh() { return http.get("/x"); }
"#;
    let http = "import axios from 'axios';\naxios.defaults.baseURL = '/api';\nexport default axios;\n";
    let expected =
        ["fa GET {?}/x medium", "fb GET {?}/x medium", "fc GET {?}/x medium", "fd GET {?}/x medium", "ff GET {?}/x medium", "fh GET {?}/x medium"];
    assert_eq!(calls_of(&[("client.ts", client), ("boot.ts", boot), ("http.ts", http), ("calls.ts", calls)], &["axios"]), expected);
}

#[test]
fn a_call_by_an_imported_client_links_to_its_route() {
    let files = [
        ("server.ts", "import express from 'express';\nconst app = express();\napp.get('/api/books/:id', (req, res) => res.json({}));\n"),
        ("src/http.ts", "import axios from 'axios';\nexport const http = axios.create({ baseURL: '/api' });\n"),
        ("src/books.ts", "import { http } from '@/http';\nexport function load(id: string) { return http.get(`/books/${id}`); }\n"),
    ];
    let g = index_sources(&files, &["express", "axios"]).unwrap();
    let e = g.edges.iter().find(|e| e.kind == marco_graph::EdgeKind::Requests).unwrap();
    assert_eq!(e.to, "endpoint:http:GET /api/books/:id");
}

#[test]
fn an_axios_client_changed_through_another_name_has_an_unknown_base() {
    let client = r#"
import axios from "axios";
export const a = axios.create({ baseURL: "/a" });
export const b = axios.create({ baseURL: "/b" });
export const c = axios.create({ baseURL: "/c" });
export const d = axios.create({ baseURL: "/d" });
const settings = { baseURL: "/e" };
settings.baseURL = "/other";
export const e = axios.create(settings);
export const kept = axios.create({ baseURL: "/kept" });
kept.defaults.timeout = 1000;
"#;
    let boot = r#"
import { a, b, c, d } from "./client";
function rebase(client: any, url: string) { client.defaults.baseURL = url; }
export function boot(url: string) {
  Object.assign(a.defaults, { baseURL: url });
  const set = b.defaults;
  set.baseURL = url;
  const { defaults } = c;
  defaults.baseURL = url;
  rebase(d, url);
}
"#;
    let calls = r#"
import { a, b, c, d, e, kept } from "./client";
export function fa() { return a.get("/x"); }
export function fb() { return b.get("/x"); }
export function fc() { return c.get("/x"); }
export function fd() { return d.get("/x"); }
export function fe() { return e.get("/x"); }
export function fk() { return kept.get("/x"); }
"#;
    let unknown = |name: &str| format!("{name} GET {{?}}/x medium");
    let expected = [unknown("fa"), unknown("fb"), unknown("fc"), unknown("fd"), unknown("fe"), "fk GET /kept/x high".into()];
    assert_eq!(calls_of(&[("client.ts", client), ("boot.ts", boot), ("calls.ts", calls)], &["axios"]), expected);
}

#[test]
fn what_is_set_for_axios_itself_holds_for_its_clients() {
    let calls = |setup: &str| {
        let files = [
            ("setup.ts", setup),
            (
                "client.ts",
                "import axios from 'axios';\nexport const bare = axios.create({ timeout: 1 });\nexport const own = axios.create({ baseURL: '/own' });\n",
            ),
            ("http.ts", "import axios from 'axios';\nexport default axios;\n"),
            ("barrel.ts", "export { default as http } from './http';\n"),
            (
                "calls.ts",
                r#"
import { bare, own } from "./client";
import { http } from "./barrel";
export function a() { return bare.get("/x"); }
export function b() { return own.get("/x"); }
export function c() { return http.get("/x"); }
"#,
            ),
        ];
        calls_of(&files, &["axios"])
    };
    let known = ["a GET /x high", "b GET /own/x high", "c GET /x high"];
    let unknown = ["a GET {?}/x medium", "b GET /own/x high", "c GET {?}/x medium"];
    assert_eq!(calls("import axios from 'axios';\naxios.defaults.timeout = 5;\n"), known);
    assert_eq!(calls("import axios from 'axios';\naxios.defaults.baseURL = window.url;\n"), unknown);
    assert_eq!(calls("import axios from 'axios';\nconst d = axios.defaults;\nd.baseURL = window.url;\n"), unknown);
    assert_eq!(calls("import axios from 'axios';\nconst { defaults: d } = axios;\nd.baseURL = window.url;\n"), unknown);
    assert_eq!(calls("import http from './http';\nhttp.defaults.baseURL = window.url;\n"), unknown);
}

#[test]
fn only_the_settings_that_change_are_unknown() {
    let code = r#"
import axios, { AxiosInstance } from "axios";
import { more } from "./elsewhere";
const a = axios.create({ baseURL: "/a" });
Object.assign(a.defaults, { timeout: 5 });
const b = axios.create({ baseURL: "/b" });
Object.assign(b.defaults, more());
const c = axios.create({ baseURL: "/c" });
c.defaults.method = "post";
const d = axios.create({ ...more(), baseURL: "/d" });
export function fa() { return a.get("/x"); }
export function fb() { return b.get("/x"); }
export function fc() { return c.request({ url: "/x" }); }
export function fd() { return d({ url: "/x" }); }
export function fe(config: any) { return a(config); }
export function ff() { return a("/x", { method: "patch" }); }
export async function fg() { const { default: axios } = await import("axios"); return axios.get("/x"); }
export function fh({ axios }: any) { return axios.get("/x"); }
"#;
    let expected =
        ["fa GET /a/x high", "fb GET {?}/x medium", "fc {?} /c/x low", "fd {?} /d/x low", "fe {?} {?} low", "ff PATCH /a/x high", "fg GET /x high"];
    assert_eq!(calls_of(&[("a.ts", code)], &["axios"]), expected);
    let cast = [
        ("client.ts", "import axios from 'axios';\nexport default axios.create({ baseURL: '/api' }) as AxiosInstance;\n"),
        ("calls.ts", "import http from './client';\nexport function a() { return http.get('/x'); }\n"),
    ];
    assert_eq!(calls_of(&cast, &["axios"]), ["a GET /api/x high"]);
}

const SHOP_PROTO: &str = r#"
syntax = "proto3";
package shop;
option go_package = "example.com/shop/genproto";
service CartService {
  rpc AddItem(Item) returns (Empty) {}
  rpc GetCart(Id) returns (Cart) {}
}
service Payments { rpc Charge(Card) returns (Receipt); }
"#;

/// The links of the gRPC endpoints: `handler < endpoint` for what serves one, `caller > endpoint` for a call.
fn grpc_links(g: &Graph) -> Vec<String> {
    let short = |id: &str| id.trim_start_matches("endpoint:grpc:").to_string();
    let mut out: Vec<String> = g
        .edges
        .iter()
        .filter_map(|e| match e.kind {
            marco_graph::EdgeKind::Serves if e.from.starts_with("endpoint:grpc:") => Some(format!("{} < {}", e.to, short(&e.from))),
            marco_graph::EdgeKind::Requests if e.to.starts_with("endpoint:grpc:") => Some(format!("{} > {}", e.from, short(&e.to))),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

#[test]
fn go_grpc_servers_and_clients() {
    let server = r#"
package main

import pb "example.com/shop/genproto"

type cart struct {
	pb.UnimplementedCartServiceServer
}

func (c *cart) AddItem(ctx context.Context, in *pb.Item) (*pb.Empty, error) { return nil, nil }
func (c *cart) GetCart(ctx context.Context, in *pb.Id) (*pb.Cart, error) { return nil, nil }
func (c *cart) helper() {}

type pay struct{}

func (p *pay) Charge(ctx context.Context, in *pb.Card) (*pb.Receipt, error) { return nil, nil }

func main() {
	srv := grpc.NewServer()
	p := &pay{}
	pb.RegisterPaymentsServer(srv, p)
}
"#;
    let client = r#"
package main

import pb "example.com/shop/genproto"

type front struct {
	carts pb.CartServiceClient
	other Local
}

type Local struct{}

func (l Local) AddItem(ctx context.Context) {}

func (f *front) add(ctx context.Context) { f.carts.AddItem(ctx, nil) }
func (f *front) local(ctx context.Context) { f.other.AddItem(ctx) }
func once(ctx context.Context, conn *grpc.ClientConn) { pb.NewCartServiceClient(conn).GetCart(ctx, nil) }
func kept(ctx context.Context, conn *grpc.ClientConn) {
	c := pb.NewPaymentsClient(conn)
	c.Charge(ctx, nil)
}
func unknown(ctx context.Context, c Thing) { c.Charge(ctx, nil) }
"#;
    let g = index_sources(&[("protos/shop.proto", SHOP_PROTO), ("server/main.go", server), ("client/main.go", client)], &[]).unwrap();
    assert_eq!(
        grpc_links(&g),
        [
            "fn:client/main.go:front.add > shop.CartService/AddItem",
            "fn:client/main.go:kept > shop.Payments/Charge",
            "fn:client/main.go:once > shop.CartService/GetCart",
            "fn:server/main.go:cart.AddItem < shop.CartService/AddItem",
            "fn:server/main.go:cart.GetCart < shop.CartService/GetCart",
            "fn:server/main.go:pay.Charge < shop.Payments/Charge",
        ]
    );
    let e = g.nodes.iter().find(|n| n.id == "endpoint:grpc:shop.CartService/GetCart").unwrap();
    assert_eq!((e.name.as_str(), &e.attrs["path"]), ("CartService/GetCart", &json!("/shop.CartService/GetCart")));
}

#[test]
fn java_grpc_servers_and_clients() {
    let server = r#"
package shop.server;
import shop.CartServiceGrpc;
public class Cart extends CartServiceGrpc.CartServiceImplBase {
    @Override
    public void addItem(Item in, StreamObserver<Empty> out) { }
    public void other() { }
}
"#;
    let client = r#"
package shop.client;
import shop.CartServiceGrpc;
public class Front {
    private final CartServiceGrpc.CartServiceBlockingStub stub;
    private final Local local;
    public void add() { stub.withDeadlineAfter(1, SECONDS).addItem(null); }
    public void once(Channel channel) { CartServiceGrpc.newBlockingStub(channel).getCart(null); }
    public void own() { local.addItem(null); }
}
class Local { void addItem(Item i) { } }
"#;
    let g = index_sources(&[("shop.proto", SHOP_PROTO), ("server/Cart.java", server), ("client/Front.java", client)], &[]).unwrap();
    assert_eq!(
        grpc_links(&g),
        [
            "fn:client/Front.java:Front.add > shop.CartService/AddItem",
            "fn:client/Front.java:Front.once > shop.CartService/GetCart",
            "fn:server/Cart.java:Cart.addItem < shop.CartService/AddItem",
        ]
    );
}

#[test]
fn python_grpc_servers_and_clients() {
    let server = r#"
import shop_pb2_grpc

class Cart(shop_pb2_grpc.CartServiceServicer):
    def AddItem(self, request, context):
        return None

    def helper(self):
        return None
"#;
    let client = r#"
import shop_pb2_grpc

class Front:
    def __init__(self, channel):
        self.carts = shop_pb2_grpc.CartServiceStub(channel)

    def add(self):
        return self.carts.AddItem(None)

def once(channel):
    stub = shop_pb2_grpc.PaymentsStub(channel)
    return stub.Charge(None)

def unknown(stub):
    return stub.Charge(None)
"#;
    let g = index_sources(&[("shop.proto", SHOP_PROTO), ("server/cart.py", server), ("client/front.py", client)], &[]).unwrap();
    assert_eq!(
        grpc_links(&g),
        [
            "fn:client/front.py:Front.add > shop.CartService/AddItem",
            "fn:client/front.py:once > shop.Payments/Charge",
            "fn:server/cart.py:Cart.AddItem < shop.CartService/AddItem",
        ]
    );
}

#[test]
fn node_grpc_servers_and_clients() {
    let server = r#"
const grpc = require("@grpc/grpc-js");
const shop = grpc.loadPackageDefinition(definition).shop;
function addItem(call, callback) { callback(null, {}); }
const server = new grpc.Server();
server.addService(shop.CartService.service, { addItem, getCart: (call, callback) => callback(null, {}) });
"#;
    let client = r#"
import * as grpc from "@grpc/grpc-js";
const shop = grpc.loadPackageDefinition(definition).shop;
const payments = new shop.Payments("payments:1", grpc.credentials.createInsecure());
export function pay() { return payments.charge({}); }
export function own(local: any) { return local.charge({}); }
"#;
    let g = index_sources(&[("shop.proto", SHOP_PROTO), ("server/index.js", server), ("client/index.ts", client)], &[]).unwrap();
    assert_eq!(
        grpc_links(&g),
        [
            "fn:client/index.ts:pay > shop.Payments/Charge",
            "fn:server/index.js:addItem < shop.CartService/AddItem",
            "fn:server/index.js:getCart > rpc CartService/GetCart < shop.CartService/GetCart",
        ]
    );
}

#[test]
fn a_grpc_call_goes_to_the_service_the_settings_name() {
    let compose = r#"
services:
  front:
    build: ./front
    environment:
      - CART_ADDR=cart-b:7070
      - PAYMENTS_ADDR=payments:50051
  cart-a:
    build: ./cart-a
  cart-b:
    build: ./cart-b
  payments:
    build: ./payments
"#;
    let server = r#"
import shop_pb2_grpc

class Cart(shop_pb2_grpc.CartServiceServicer):
    def AddItem(self, request, context):
        return None
"#;
    let client = r#"
import shop_pb2_grpc

def add(channel):
    return shop_pb2_grpc.CartServiceStub(channel).AddItem(None)

def pay(channel):
    return shop_pb2_grpc.PaymentsStub(channel).Charge(None)
"#;
    let graph = |compose: &str| {
        let files = [
            ("docker-compose.yml", compose),
            ("shop.proto", SHOP_PROTO),
            ("cart-a/cart.py", server),
            ("cart-b/cart.py", server),
            ("payments/Program.cs", ""),
            ("front/front.py", client),
        ];
        index_sources(&files, &[]).unwrap()
    };
    let call = |g: &Graph, from: &str| {
        let id = format!("fn:front/front.py:{from}");
        g.edges.iter().find(|e| e.kind == marco_graph::EdgeKind::Requests && e.from == id).unwrap().clone()
    };
    let g = graph(compose);
    let add = call(&g, "add");
    assert_eq!((add.to.as_str(), add.provenance.confidence), ("endpoint:grpc:cart-b:shop.CartService/AddItem", Confidence::Medium));
    assert_eq!(add.attrs["config"][0]["variable"], json!("CART_ADDR"));
    let contains = edges(&g, marco_graph::EdgeKind::Contains);
    assert!(contains.contains(&("service:cart-a", "endpoint:grpc:cart-a:shop.CartService/AddItem")), "{contains:?}");
    // No code of the payments service is read: it is known by its name and the setting.
    let pay = call(&g, "pay");
    assert_eq!((pay.to.as_str(), &pay.attrs["service"]), ("endpoint:grpc:shop.Payments/Charge", &json!("service:payments")));
    // Without the settings, neither is a guess.
    let g = graph(&compose.replace("cart-b:7070", "elsewhere:1").replace("payments:50051", "elsewhere:2"));
    let (add, pay) = (call(&g, "add"), call(&g, "pay"));
    assert_eq!((add.to.as_str(), add.provenance.confidence), ("endpoint:grpc:shop.CartService/AddItem", Confidence::Low));
    assert!(!add.attrs.contains_key("service") && !pay.attrs.contains_key("service"));
}

/// The calls among the gRPC links of files next to `SHOP_PROTO`, without the endpoint's package.
fn grpc_calls(files: &[(&str, &str)]) -> Vec<String> {
    let mut all = vec![("shop.proto", SHOP_PROTO)];
    all.extend(files);
    grpc_links(&index_sources(&all, &[]).unwrap()).into_iter().filter(|l| l.contains(" > shop.")).collect()
}

#[test]
fn a_name_that_hides_a_grpc_client_is_not_one() {
    let go = r#"
package main

import pb "example.com/shop/genproto"

var client pb.CartServiceClient

func used(ctx context.Context) { client.GetCart(ctx) }
func loop(items []Cache) { for _, client := range items { client.GetCart(1) } }
func kind(x any) { switch client := x.(type) { case *Cache: client.GetCart(2) } }
func made() { client, err := newCache(); client.GetCart(err) }
func result() (client Cache, err error) { client.GetCart(3); return }
func received(c chan Cache) { select { case client := <-c: client.GetCart(4) } }
func many(client ...Cache) { client.GetCart(5) }
func connect() (pb.CartServiceClient, error) { return nil, nil }
func first(ctx context.Context) { c, err := connect(); c.AddItem(ctx, err) }
"#;
    assert_eq!(grpc_calls(&[("a/main.go", go)]), ["fn:a/main.go:first > shop.CartService/AddItem", "fn:a/main.go:used > shop.CartService/GetCart"]);

    let python = r#"
import shop_pb2_grpc

stub = shop_pb2_grpc.PaymentsStub(channel)

def used():
    return stub.Charge(1)

def loop(channels):
    for stub in channels:
        stub.Charge(2)

def opened():
    with make_cache() as stub:
        stub.Charge(3)

def unpacked():
    stub, other = pair()
    stub.Charge(4)

def inner():
    return [stub.Charge(5) for stub in stubs()], (lambda stub: stub.Charge(6))
"#;
    assert_eq!(grpc_calls(&[("a.py", python)]), ["fn:a.py:used > shop.Payments/Charge"]);

    let js = r#"
const grpc = require("@grpc/grpc-js");
const shop = loadProto("shop.proto").shop;
function loadProto(path) { return grpc.loadPackageDefinition(load(path)); }
export function used(cb) { const client = new shop.CartService(addr, creds); client.getCart({}, cb); }
export function other(id) { const client = redis.createClient(); return client.getCart(id); }
export function param(client, id) { return client.getCart(id); }
export function pattern({ client }, id) { return client.getCart(id); }
export function loop(all, id) { for (const client of all) client.getCart(id); }
let either = new shop.CartService(addr, creds);
export function swap() { either = new Cache(); }
export function both(id) { return either.getCart(id); }
class A { constructor() { this.client = new shop.Payments(addr, creds); } pay() { return this.client.charge({}); } }
class B { constructor() { this.client = new Cache(); } pay() { return this.client.charge({}); } }
"#;
    assert_eq!(grpc_calls(&[("a.js", js)]), ["fn:a.js:A.pay > shop.Payments/Charge", "fn:a.js:used > shop.CartService/GetCart"]);
}

#[test]
fn a_grpc_client_can_be_imported() {
    let client = r#"
import { credentials } from "@grpc/grpc-js";
import { CartServiceClient } from "./gen/shop";
export const carts = new CartServiceClient("cart:1", credentials.createInsecure());
"#;
    let calls = r#"
import { carts } from "./client";
export function get(cb) { carts.getCart({}, cb); }
export function own(carts, cb) { carts.getCart({}, cb); }
"#;
    assert_eq!(grpc_calls(&[("client.ts", client), ("calls.ts", calls)]), ["fn:calls.ts:get > shop.CartService/GetCart"]);
}

#[test]
fn another_products_generated_code_is_not_this_service() {
    let go = r#"
package main

import "github.com/Azure/sdk/armpayments"

func pay(ctx context.Context) { c := armpayments.NewPaymentsClient(1); c.Charge(ctx) }
"#;
    let js = r#"
import * as grpc from "@grpc/grpc-js";
import * as models from "./models";
export function save(data) { const p = new models.Payments(data); p.charge(); }
"#;
    let python = "from google.cloud import billing_pb2_grpc\n\ndef pay(c):\n    return billing_pb2_grpc.PaymentsStub(c).Charge(1)\n";
    let java = r#"
package app;
import com.google.billing.PaymentsGrpc;
class Pay { void pay(Channel c) { PaymentsGrpc.newBlockingStub(c).charge(null); } }
"#;
    let mods = "module example.com/app\n";
    assert_eq!(grpc_calls(&[("go.mod", mods), ("a/main.go", go), ("a.js", js), ("a.py", python), ("Pay.java", java)]), [] as [&str; 0]);
}

#[test]
fn a_grpc_server_whose_code_is_not_found_still_counts() {
    let compose = r#"
services:
  web:
    build: ./web
    environment:
      - CART_ADDR=b:7000
  a:
    build: ./a
  b:
    build: ./b
"#;
    let go = r#"
package main

import pb "example.com/shop/genproto"

type cart struct{ pb.UnimplementedCartServiceServer }

func (c *cart) GetCart(ctx context.Context, in *pb.Id) (*pb.Cart, error) { return nil, nil }
func main() { pb.RegisterCartServiceServer(srv, &cart{}) }
"#;
    let go_other = r#"
package main

import (
	pb "example.com/shop/genproto"
	"example.com/lib"
)

func main() { pb.RegisterCartServiceServer(srv, lib.NewServer()) }
"#;
    let js = r#"
const shop = require("@grpc/grpc-js").loadPackageDefinition(definition).shop;
server.addService(shop.CartService.service, { getCart: (call, callback) => callback(null, {}) });
"#;
    let js_other = r#"
const shop = require("@grpc/grpc-js").loadPackageDefinition(definition).shop;
server.addService(shop.CartService.service, require("lib"));
"#;
    let web = "import shop_pb2_grpc\n\ndef get(c):\n    return shop_pb2_grpc.CartServiceStub(c).GetCart(1)\n";
    for (a, b) in
        [(("a/main.go", go), ("b/main.go", go_other)), (("a/index.js", js), ("b/index.js", js_other)), (("a/main.go", go), ("b/index.js", js_other))]
    {
        let g = index_sources(&[("docker-compose.yml", compose), ("shop.proto", SHOP_PROTO), a, b, ("web/web.py", web)], &[]).unwrap();
        let links = grpc_links(&g);
        assert!(links.contains(&"fn:web/web.py:get > b:shop.CartService/GetCart".to_string()), "{} {}: {links:?}", a.0, b.0);
        assert!(links.iter().any(|l| l.ends_with(" < a:shop.CartService/GetCart")), "{links:?}");
    }
}

#[test]
fn a_java_helper_is_not_the_grpc_method() {
    let java = r#"
package server;
public class Cart extends shop.CartServiceGrpc.CartServiceImplBase {
    private Item getCart(String id) { return null; }
    @Override
    public void getCart(Id in, StreamObserver<Cart> out) { }
}
"#;
    let g = index_sources(&[("shop.proto", SHOP_PROTO), ("Cart.java", java)], &[]).unwrap();
    let e = g.nodes.iter().find(|n| n.id == "endpoint:grpc:shop.CartService/GetCart").unwrap();
    assert_eq!(e.locations[0].line, 5);
}

#[test]
fn only_generated_clients_are_grpc_clients() {
    let own = r#"
// grpc
import { Payments } from "./pay";
import { CartService } from "./grpc/cart";
const pay = new Payments(config.credentials.apiKey);
const carts = new CartService("x");
export function a() { return pay.charge(1); }
export function b() { return carts.getCart(1); }
"#;
    let files =
        [("own.ts", own), ("pay.ts", "export class Payments { charge(n) {} }\n"), ("grpc/cart.ts", "export class CartService { getCart(n) {} }\n")];
    assert_eq!(grpc_calls(&files), [] as [&str; 0]);

    let loader = "import * as grpc from '@grpc/grpc-js';\nexport async function load() { return grpc.loadPackageDefinition(d).shop; }\n";
    let uses = r#"
import { load } from "./load"; // grpc
let kept;
export async function once(cb) { const shop = await load(); const c = new shop.CartService("a", creds); c.getCart({}, cb); }
export async function lazy(cb) { const shop = await load(); kept = kept || new shop.Payments("a", creds); kept.charge({}, cb); }
export async function lazier(cb) { const shop = await load(); let c; c ??= new shop.CartService("a", creds); c.addItem({}, cb); }
const shop = load();
const client = new shop.CartService("a", creds);
export function standard(x = client) { client.getCart({}); }
"#;
    assert_eq!(
        grpc_calls(&[("load.ts", loader), ("uses.ts", uses)]),
        [
            "fn:uses.ts:lazier > shop.CartService/AddItem",
            "fn:uses.ts:lazy > shop.Payments/Charge",
            "fn:uses.ts:once > shop.CartService/GetCart",
            "fn:uses.ts:standard > shop.CartService/GetCart",
        ]
    );
}

#[test]
fn java_grpc_names_by_package() {
    let call = |imports: &str| {
        format!("package web;\n{imports}\nclass Web {{ private CartServiceGrpc.CartServiceBlockingStub s; void get() {{ s.getCart(null); }} }}\n")
    };
    assert_eq!(grpc_calls(&[("Web.java", &call("import com.vendor.billing.*;"))]), [] as [&str; 0]);
    let expected = ["fn:Web.java:Web.get > shop.CartService/GetCart"];
    assert_eq!(grpc_calls(&[("Web.java", &call("import java.util.*;\nimport com.example.shop.*;"))]), expected);
    assert_eq!(grpc_calls(&[("Web.java", &call("import static shop.CartServiceGrpc.newBlockingStub;"))]), expected);

    let java = r#"
package shop;
class Base extends CartServiceGrpc.CartServiceImplBase {
    @Override public void getCart(Id a, StreamObserver<Cart> o) { }
}
class Impl extends Base { private Cart getCart(String id) { return null; } }
class Only extends CartServiceGrpc.CartServiceImplBase { private Item addItem(String id) { return null; } }
"#;
    let g = index_sources(&[("shop.proto", SHOP_PROTO), ("Base.java", java)], &[]).unwrap();
    assert_eq!(grpc_links(&g), ["fn:Base.java:Base.getCart < shop.CartService/GetCart"]);
    let vertx = "package shop;\nclass V extends CartServiceGrpc.CartServiceImplBase { public Future<Cart> getCart(Id id) { return null; } }\n";
    let g = index_sources(&[("shop.proto", SHOP_PROTO), ("V.java", vertx)], &[]).unwrap();
    assert_eq!(grpc_links(&g), ["fn:V.java:V.getCart < shop.CartService/GetCart"]);
}

#[test]
fn python_grpc_stub_names() {
    let code = r#"
from gen.shop_pb2_grpc import (
    CartServiceStub,
)
from app.stub import settings
import tools.stub

stub = CartServiceStub(channel)
seen = {}

def used():
    seen[stub] = 1
    return stub.GetCart(1)

def matched(v):
    match v:
        case [stub]:
            stub.GetCart(2)

def local():
    from fakes import stub
    stub.GetCart(3)

def renamed():
    from fakes import fake as stub
    stub.GetCart(4)
"#;
    assert_eq!(grpc_calls(&[("a.py", code)]), ["fn:a.py:used > shop.CartService/GetCart"]);
}

#[test]
fn go_grpc_packages_with_a_version() {
    let proto = "package shop.v1; service Carts { rpc Get(A) returns (B); }";
    let go = r#"
package main

import shopv1 "buf.build/gen/go/acme/shopv1"

func get(ctx context.Context) { shopv1.NewCartsClient(conn).Get(ctx, nil) }
"#;
    let g = index_sources(&[("shop.proto", proto), ("go.mod", "module example.com/app\n"), ("main.go", go)], &[]).unwrap();
    assert_eq!(grpc_links(&g), ["fn:main.go:get > shop.v1.Carts/Get"]);
}
