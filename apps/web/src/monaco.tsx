import { useEffect, useRef } from 'react';
import * as monaco from 'monaco-editor';
import EditorWorker from 'monaco-editor/esm/vs/editor/editor.worker?worker';
import HtmlWorker from 'monaco-editor/esm/vs/language/html/html.worker?worker';
import CssWorker from 'monaco-editor/esm/vs/language/css/css.worker?worker';
import TsWorker from 'monaco-editor/esm/vs/language/typescript/ts.worker?worker';

self.MonacoEnvironment = {
  getWorker(_id: string, label: string) {
    if (label === 'html') return new HtmlWorker();
    if (label === 'css') return new CssWorker();
    if (label === 'javascript' || label === 'typescript') return new TsWorker();
    return new EditorWorker();
  },
};
export default function SourceEditor({ path, value, readOnly, change }: { path: string; value: string; readOnly: boolean; change: (value: string) => void }) {
  const host = useRef<HTMLDivElement>(null);
  const instance = useRef<monaco.editor.IStandaloneCodeEditor | null>(null);
  const handler = useRef(change);
  const latest = useRef({ value, readOnly });
  useEffect(() => { handler.current = change; latest.current = { value, readOnly }; }, [change, value, readOnly]);
  useEffect(() => {
    if (!host.current) return;
    const model = monaco.editor.createModel(latest.current.value, path.endsWith('.html') ? 'html' : path.endsWith('.css') ? 'css' : 'javascript');
    const editor = monaco.editor.create(host.current, { model, automaticLayout: true, minimap: { enabled: false }, theme: 'vs-dark',
      fontSize: 13, readOnly: latest.current.readOnly, scrollBeyondLastLine: false, ariaLabel: `Source: ${path}` });
    instance.current = editor;
    const subscription = model.onDidChangeContent(() => handler.current(model.getValue()));
    return () => { subscription.dispose(); editor.dispose(); model.dispose(); instance.current = null; };
  }, [path]);
  useEffect(() => { instance.current?.updateOptions({ readOnly }); }, [readOnly]);
  return <div ref={host} className="editor-surface" />;
}