import { lazy, Suspense, useLayoutEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { flushSync } from 'react-dom';
import parse, { Element, attributesToProps } from 'html-react-parser';
import { start } from './controller';
import type { SourceProps } from './SourceView';
import './styles.css';

const SourceView = lazy(() => import('./SourceView').then(module => ({ default: module.SourceView })));

// The controller emits escaped presentation templates. Parse them into React elements,
// never browser HTML: React reconciles the existing nodes and keeps pane scroll/focus.
// No scripts, event attributes, or arbitrary imported markup are executed here.
function View({ markup }: { markup: string }) {
  return parse(markup, { replace(node) {
    if (node instanceof Element && node.name === 'input' && node.attribs.id === 'q') {
      const props = attributesToProps(node.attribs);
      return <input {...props} defaultValue={undefined} value={node.attribs.value} onChange={() => {}} />;
    }
    if (node instanceof Element && node.name === 'marco-source') {
      const props: SourceProps = JSON.parse(node.attribs['data-props']);
      return <Suspense fallback={<div className="empty">Loading source…</div>}><SourceView key={`${props.file}:${props.side}`} {...props} /></Suspense>;
    }
  } });
}
function App() {
  const [markup, setMarkup] = useState('');
  const [toast, setToast] = useState<string | null>(null);
  useLayoutEffect(() => {
    // Start after this commit so synchronous controller updates can focus new nodes.
    let disposed = false;
    let cleanup: (() => void) | undefined;
    queueMicrotask(() => { if (!disposed) cleanup = start(
      (next: string) => flushSync(() => setMarkup(next)),
      (next: string | null) => flushSync(() => setToast(next)),
    ); });
    return () => { disposed = true; cleanup?.(); };
  }, []);
  return <><View markup={markup} />{toast && <div className="busy" role="status">{toast}</div>}</>;
}
createRoot(document.getElementById('root')!).render(<App />);
