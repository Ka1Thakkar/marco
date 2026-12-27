import { forwardRef, useEffect, useImperativeHandle, useMemo } from "react";
import { useCamera } from "./camera";
import { DiffKey, ZoomBar, type CanvasAPI } from "./Canvas";
import { ViewSwitch } from "./FlowView";
import { Icon } from "./Icon";
import { keyHint } from "./shortcuts";
import { useStore } from "./store";
import {
  MAP_NODE_H,
  PROTOCOLS,
  filterMap,
  layoutMap,
  lit,
  mapDiff,
  mapPath,
  shows,
  systemMap,
  toggled,
  type Call,
  type MapLink,
  type MapNode,
  type MapOptions,
  type SystemMap as Map_,
} from "./mapgraph";
import type { Graph, Location } from "./types";

/** The map of the shown graph, or in compare mode both refs merged. */
export function graphMap(graph: Graph, mode: string): Map_ {
  const c = graph.compare;
  if (mode !== "compare" || !c) return systemMap(graph);
  return mapDiff(systemMap(c.base), systemMap(c.head === "self" ? graph : c.head));
}

/**
 * Services as boxes and the calls between them as arrows, left to right in the
 * direction calls go. Events go through a topic. Clicking a service or an arrow
 * lights it and lists its calls in the inspector.
 */
export const SystemMapView = forwardRef<CanvasAPI, { graph: Graph; mapOnly?: boolean }>(function SystemMapView({ graph, mapOnly = false }, ref) {
  const { s, dispatch } = useStore();
  const { svg, world, moved, zoom, fitBox, handlers } = useCamera(".mn,.ml");
  const options = s.mapFilters;
  const setOptions = (mapFilters: MapOptions) => dispatch({ type: "patch", value: { mapFilters } });
  const all = useMemo(() => graphMap(graph, s.mode), [graph, s.mode]);
  const map = useMemo(() => filterMap(all, options), [all, options]);
  const L = useMemo(() => layoutMap(map), [map]);
  const focus = s.mapFocus;
  const on = useMemo(() => lit(map, focus), [map, focus]);
  const fit = () => fitBox({ x: 0, y: 0, w: L.width, h: L.height });
  useImperativeHandle(ref, () => ({ zoom, fit }));
  useEffect(() => void fit(), [L]);
  const pick = (id: string | null) => dispatch({ type: "patch", value: { mapFocus: id === focus ? null : id } });
  const compare = s.mode === "compare";
  const fade = compare && s.fadeSame;
  const present = new Set(all.links.map((l) => l.protocol));
  const services = all.nodes.filter((n) => n.kind !== "topic").length;
  const focusName = focus ? (map.nodes.find((n) => n.id === focus)?.name ?? linkName(map, focus)) : null;
  return (
    <div className="canvas mapview">
      <div className="crumbs">
        <button className="crumb" onClick={() => (focus ? pick(null) : fit())}>
          System
        </button>
        {focusName && (
          <>
            <span className="sepa">/</span>
            <span className="crumb cur">{focusName}</span>
            <button className="crumb" onClick={() => pick(null)} aria-label="Show the whole map" title="Show the whole map">
              <Icon name="close" />
            </button>
          </>
        )}
        <ViewSwitch mapOnly={mapOnly} />
        <span className="views mapfilter" role="group" aria-label="Protocols">
          {PROTOCOLS.filter(([p]) => present.has(p)).map(([p, name]) => (
            <button
              key={p}
              data-protocol={p}
              className={shows(options, p) ? "on" : ""}
              aria-pressed={shows(options, p)}
              title={p === "infra" ? "Links to config servers, registries, message brokers and monitoring" : undefined}
              onClick={() => setOptions(toggled(options, p))}
            >
              {name}
            </button>
          ))}
          <button
            data-sure
            className={options.sureOnly ? "on" : ""}
            aria-pressed={options.sureOnly}
            title="Leave out calls marco could not pin down"
            onClick={() => setOptions({ ...options, sureOnly: !options.sureOnly })}
          >
            Sure only
          </button>
          <button
            data-isolated
            className={options.isolated ? "on" : ""}
            aria-pressed={options.isolated}
            title="Show services that call nothing and are called by nothing"
            onClick={() => setOptions({ ...options, isolated: !options.isolated })}
          >
            Unlinked{map.hidden ? ` (${map.hidden})` : ""}
          </button>
        </span>
        <DiffKey />
      </div>
      {!map.nodes.length && (
        <div className="empty">
          {!services
            ? "No services were found. marco finds them in docker-compose files, Helm charts, Dockerfiles and package manifests."
            : !all.links.length
              ? `${services} services were found, but no calls between them. Calls show here once marco finds a client call that another service answers.`
              : !options.infra && all.links.every((l) => l.protocol === "infra")
                ? "The only links found are to infrastructure. Turn on Infrastructure to see them."
                : "Nothing matches the filters."}
        </div>
      )}
      <svg ref={svg} className="world" {...handlers} onClick={() => !moved.current && focus && pick(null)}>
        <defs>
          {["n", "on", "add", "rem", "chg"].map((id) => (
            <marker key={id} id={"ma-" + id} viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
              <path d="M 0 0 L 10 5 L 0 10 z" fill={`var(--${{ n: "eline", on: "ink", add: "add", rem: "rem", chg: "chg" }[id]})`} />
            </marker>
          ))}
        </defs>
        <g ref={world}>
          {L.rest !== null && (
            <text className="maprest" x={40} y={L.rest - 10}>
              {!options.infra && all.links.some((l) => l.protocol === "infra") ? "No links found, except to infrastructure" : "No links found"}
            </text>
          )}
          {map.links.map((l) => {
            const a = L.placed.get(l.from),
              b = L.placed.get(l.to);
            if (!a || !b) return null;
            const twin = (l.protocol === "infra" || l.protocol === "data") && map.links.some((o) => o !== l && o.from === l.from && o.to === l.to);
            const p = mapPath(a, b, twin ? 10 : 0);
            const isOn = on?.links.has(l.key) ?? false;
            const dim = on ? !isOn : fade && !l.diff;
            const marker = compare && l.diff ? l.diff : isOn ? "on" : "n";
            return (
              <g
                key={l.key}
                className={`ml ${l.protocol} ${l.confidence === "low" ? "low" : ""} ${compare ? (l.diff ?? "") : ""} ${isOn ? "on" : ""} ${dim ? "dim" : ""}`}
                data-link={l.key}
                onClick={(e) => {
                  e.stopPropagation();
                  if (!moved.current) pick(l.key);
                }}
              >
                <title>{`${linkName(map, l.key)}: ${count(l.calls.length, isSetting(l))}, ${l.confidence} confidence`}</title>
                <path className="hit" d={p.d} />
                <path d={p.d} markerEnd={`url(#ma-${marker})`} />
                <text x={p.x} y={p.y} textAnchor="middle">
                  {l.calls.length}
                </text>
              </g>
            );
          })}
          {[...L.placed.values()].map(({ node, x, y, w, text }) => {
            const dim = on ? !on.nodes.has(node.id) : fade && !node.diff && !map.links.some((l) => l.diff && (l.from === node.id || l.to === node.id));
            return (
              <g
                key={node.id}
                className={`mn ${node.kind} ${focus === node.id ? "sel" : ""} ${compare ? (node.diff ?? "") : ""} ${dim ? "dim" : ""}`}
                data-node={node.id}
                onClick={(e) => {
                  e.stopPropagation();
                  if (!moved.current) pick(node.id);
                }}
              >
                <title>{`${node.name}\n${kindText(node)}`}</title>
                {node.kind === "datastore" ? (
                  <>
                    <path d={cylinder(x, y, w)} />
                    <path className="lid" d={`M${x} ${y + LID} A${w / 2} ${LID} 0 0 0 ${x + w} ${y + LID}`} />
                  </>
                ) : (
                  <rect x={x} y={y} width={w} height={MAP_NODE_H} rx={node.kind === "topic" ? MAP_NODE_H / 2 : 7} />
                )}
                <text x={x + w / 2} y={y + (node.kind === "datastore" ? 23 : 19)} textAnchor="middle">
                  {text}
                </text>
                <text className="sub" x={x + w / 2} y={y + (node.kind === "datastore" ? 37 : 34)} textAnchor="middle">
                  {subtitle(node)}
                </text>
              </g>
            );
          })}
        </g>
      </svg>
      <ZoomBar zoom={zoom} fits={[["fit", "fit", "Fit the map", () => fit()]]} />
    </div>
  );
});

const isCompose = (l: MapLink) => l.calls.every((c) => c.via === "compose");
const isSetting = (l: MapLink) => l.protocol === "data" || l.protocol === "infra" || isCompose(l);
function count(n: number, setting = false) {
  return setting ? (n === 1 ? "1 setting" : `${n} settings`) : n === 1 ? "1 call" : `${n} calls`;
}
const ROLES: Record<string, string> = { config: "config server", registry: "service registry", broker: "message broker", monitoring: "monitoring" };
const roleText = (n: MapNode) => (n.role ? `${ROLES[n.role] ?? n.role}${n.product ? ` (${n.product})` : ""}` : "service");
/** Half the height of a database's lid. */
const LID = 6;
/** A cylinder: a box whose top and bottom are half-ellipses. */
function cylinder(x: number, y: number, w: number) {
  const r = w / 2,
    h = MAP_NODE_H;
  return `M${x} ${y + LID} A${r} ${LID} 0 0 1 ${x + w} ${y + LID} V${y + h - LID} A${r} ${LID} 0 0 1 ${x} ${y + h - LID} Z`;
}
function kindText(n: MapNode) {
  if (n.kind === "topic") return "topic";
  if (n.kind === "datastore") return `database (${n.engine})${n.source ? `, from ${n.source}` : ""}`;
  return `${roleText(n)}${n.source ? `, from ${n.source}` : ""}`;
}
function subtitle(n: MapNode) {
  if (n.kind === "topic") return "topic";
  if (n.kind === "datastore") return n.engine ?? "database";
  if (n.role && !n.endpoints.length && !n.unlinked.length) return ROLES[n.role] ?? n.role;
  const parts = [n.endpoints.length === 1 ? "1 endpoint" : `${n.endpoints.length} endpoints`];
  if (n.unlinked.length) parts.push(`${n.unlinked.length} unlinked`);
  return parts.join(" · ");
}
function linkName(map: Map_, key: string) {
  const l = map.links.find((l) => l.key === key);
  if (!l) return key;
  const name = (id: string) => map.nodes.find((n) => n.id === id)?.name ?? id.replace(/^[a-z]+:/, "");
  return `${name(l.from)} → ${name(l.to)}`;
}

/** The inspector beside the map: the picked link's calls, the picked service, or a summary. */
export function MapInspector({ graph }: { graph: Graph }) {
  const { s, dispatch } = useStore();
  const all = useMemo(() => graphMap(graph, s.mode), [graph, s.mode]);
  const map = useMemo(() => filterMap(all, s.mapFilters), [all, s.mapFilters]);
  const focus = s.mapFocus;
  const link = map.links.find((l) => l.key === focus);
  const node = all.nodes.find((n) => n.id === focus);
  const open = (at?: Location) =>
    at &&
    dispatch({
      type: "patch",
      value: { file: at.file, line: at.line, side: "head", panes: { ...s.panes, bottom: true } },
    });
  const pick = (id: string) => dispatch({ type: "patch", value: { mapFocus: id } });
  const name = (id: string) => all.nodes.find((n) => n.id === id)?.name ?? id;
  const linkRow = (l: MapLink, other: string) => (
    <button key={l.key} className={`it leave ${s.mode === "compare" ? (l.diff ?? "") : ""}`} data-link={l.key} onClick={() => pick(l.key)}>
      <i className={"cdot " + l.confidence} />
      <span className="sp-state">{name(other)}</span>
      <small>{count(l.calls.length, isSetting(l))}</small>
    </button>
  );
  return (
    <>
      <div className="ptabs">
        <button className="on">Inspector</button>
        <span className="sp" />
        <button
          className="x"
          data-toggle="right"
          aria-label="Hide right panel"
          title={"Hide right panel" + keyHint("panes.right", s.kover)}
          onClick={() => dispatch({ type: "pane", pane: "right" })}
        >
          <Icon name="close" />
        </button>
      </div>
      <div className="pbody ins mapins">
        {link ? (
          <>
            <div className="head">
              <div className="kicker">
                {isCompose(link) ? "linked in compose" : { event: "events", http: "HTTP calls", data: "keeps data in", other: "calls", infra: "runs on" }[link.protocol]}
              </div>
              <h2>
                <button className="nm" onClick={() => pick(link.from)}>
                  {name(link.from)}
                </button>{" "}
                <span className="arrow">→</span>{" "}
                <button className="nm" onClick={() => pick(link.to)}>
                  {name(link.to)}
                </button>
              </h2>
              <div className="facts">
                <span className={"badge " + link.confidence}>
                  <i className={"cdot " + link.confidence} />
                  {link.confidence} confidence
                </span>
                <span>{count(link.calls.length, isSetting(link))}</span>
              </div>
              {isSetting(link) && <p className="reason">{settingReason(link)}</p>}
            </div>
            <h4>
              {isSetting(link) ? "Settings" : "Calls"}
              <span className="n">{link.calls.length}</span>
            </h4>
            {link.calls.map((c, i) => (
              <CallItem key={i} call={c} open={open} topic={all.nodes.find((n) => n.id === link.from)?.kind === "topic"} />
            ))}
          </>
        ) : node ? (
          <>
            <div className="head">
              <div className="kicker">{kindText(node)}</div>
              <h2>{node.name}</h2>
              <div className="facts">
                {node.hosts.length > 0 && <span>host {node.hosts.join(", ")}</span>}
                {node.ports.length > 0 && <span>port {node.ports.join(", ")}</span>}
                {node.location && (
                  <button className="loc" onClick={() => open(node.location)}>
                    {node.location.file}:{node.location.line}
                  </button>
                )}
              </div>
            </div>
            {(node.kind !== "datastore" || map.links.some((l) => l.from === node.id)) && (
              <>
                <h4>
                  Calls<span className="n">{map.links.filter((l) => l.from === node.id).length}</span>
                </h4>
                {map.links.filter((l) => l.from === node.id).map((l) => linkRow(l, l.to))}
                {!map.links.some((l) => l.from === node.id) && <div className="none">It calls no other service.</div>}
              </>
            )}
            <h4>
              {node.kind === "datastore" || node.role ? "Used by" : "Called by"}
              <span className="n">{map.links.filter((l) => l.to === node.id).length}</span>
            </h4>
            {map.links.filter((l) => l.to === node.id).map((l) => linkRow(l, l.from))}
            {!map.links.some((l) => l.to === node.id) && (
              <div className="none">
                {node.kind === "datastore"
                  ? "No service's settings name it."
                  : all.links.some((l) => l.to === node.id && l.protocol === "infra") && !s.mapFilters.infra
                    ? "Turn on Infrastructure to see the services that use it."
                    : node.role
                      ? "No service was found to use it."
                      : "No other service calls it."}
              </div>
            )}
            {node.kind !== "topic" && node.endpoints.length + node.unlinked.length > 0 && (
              <>
                <h4>
                  Endpoints<span className="n">{node.endpoints.length}</span>
                </h4>
                {node.endpoints.map((e) => (
                  <button key={e.id} className="it leave" onClick={() => open(e.location)}>
                    <span className="n mono">{e.name}</span>
                  </button>
                ))}
                {node.unlinked.length > 0 && (
                  <>
                    <h4>
                      Not matched to a service<span className="n">{node.unlinked.length}</span>
                    </h4>
                    {node.unlinked.map((c, i) => (
                      <CallItem key={i} call={c} open={open} />
                    ))}
                  </>
                )}
              </>
            )}
          </>
        ) : (
          <>
            <div className="head">
              <h2>System</h2>
              <div className="facts">
                <span>{all.nodes.filter((n) => n.kind === "service").length} services</span>
                {all.nodes.some((n) => n.kind === "datastore") && <span>{all.nodes.filter((n) => n.kind === "datastore").length} databases</span>}
                <span>{all.links.filter((l) => l.protocol !== "infra").length} links</span>
                {all.links.some((l) => l.protocol === "infra") && <span>{all.links.filter((l) => l.protocol === "infra").length} to infrastructure</span>}
                {all.nodes.some((n) => n.kind === "topic") && <span>{all.nodes.filter((n) => n.kind === "topic").length} topics</span>}
              </div>
              <p className="reason">
                Services come from docker-compose, Helm, Kubernetes manifests, Dockerfiles and package manifests. A
                link is a call in one service's code that marco matched to an endpoint another service serves, often
                through the URLs its deployment config sets, or whose URL names a service where no single endpoint
                fits, or a path that an nginx or Apache configuration, or a Zuul gateway's service registry,
                forwards to it. Where marco finds none, a compose links entry between two services stands in. A
                database is a service whose image is one, linked from the services whose settings name its host.
                Links from settings to config servers, registries, message brokers and monitoring are off until you
                turn on Infrastructure.
              </p>
            </div>
            <h4>
              Links<span className="n">{map.links.length}</span>
            </h4>
            {[...map.links]
              .sort((a, b) => b.calls.length - a.calls.length || a.key.localeCompare(b.key))
              .map((l) => (
                <button key={l.key} className={`it leave ${s.mode === "compare" ? (l.diff ?? "") : ""}`} data-link={l.key} onClick={() => pick(l.key)}>
                  <i className={"cdot " + l.confidence} />
                  <span className="n">{linkName(map, l.key)}</span>
                  <small>{count(l.calls.length, isSetting(l))}</small>
                </button>
              ))}
            {!map.links.length && <div className="none">No calls between services were found.</div>}
          </>
        )}
      </div>
    </>
  );
}

/** Why marco drew a link that comes from settings. */
function settingReason(l: MapLink) {
  if (isCompose(l)) return "Compose links the first service to the second, but marco found no call from one to the other.";
  const what = l.protocol === "data" ? "database" : "infrastructure";
  if (l.confidence === "high") return `These settings name the ${what}'s host.`;
  if (l.calls.some((c) => c.endpoint.name === "library"))
    return "Its build file has the client library, and only one service in the workspace is a server for it. No setting marco reads names it.";
  return `The service depends_on the ${what} in compose, but no setting marco reads names it.`;
}

const base = (file: string) => file.slice(file.lastIndexOf("/") + 1);

/** One call: the code that makes it, the endpoint, the handler that answers, and the config that filled in its URL. */
function CallItem({ call, open, topic = false }: { call: Call; open: (at?: Location) => void; topic?: boolean }) {
  if (call.setting)
    return (
      <div className="it call" data-setting={call.endpoint.name}>
        <div className="tr-top">
          <span className="trig mono">{call.endpoint.name}</span>
          <span className="tconf">
            <i className={"cdot " + call.confidence} />
            {call.confidence}
          </span>
        </div>
        <div className="side">
          <span className="who val">{call.client.name}</span>
          {call.client.location && (
            <button className="loc" title={`${call.client.location.file}:${call.client.location.line}`} onClick={() => open(call.client.location)}>
              {base(call.client.location.file)}:{call.client.location.line}
            </button>
          )}
        </div>
      </div>
    );
  const end = (label: string, side?: { name: string; location?: Location }) =>
    side && (
      <div className="side">
        <span className="lbl">{label}</span>
        <span className="who">{side.name}</span>
        {side.location && (
          <button className="loc" title={`${side.location.file}:${side.location.line}`} onClick={() => open(side.location)}>
            {base(side.location.file)}:{side.location.line}
          </button>
        )}
      </div>
    );
  return (
    <div className="it call" data-call={call.endpoint.id}>
      <div className="tr-top">
        <span className="trig mono">{call.endpoint.name}</span>
        <span className="tconf">
          <i className={"cdot " + call.confidence} />
          {call.confidence}
        </span>
      </div>
      {!topic && end(call.via ? `client (${call.via})` : "client", call.client)}
      {end("handler", call.handler)}
      {call.unmatched && <div className="why">The URL names this service, but marco matched no single endpoint there.</div>}
      {call.code && call.code !== call.endpoint.name && <div className="g">{call.code}</div>}
      {call.config?.map((c) => (
        <div key={c.variable + c.file} className="why">
          {c.variable} = {c.value}{" "}
          <button className="loc" onClick={() => open({ file: c.file, line: c.line })}>
            {base(c.file)}:{c.line}
          </button>
        </div>
      ))}
    </div>
  );
}
