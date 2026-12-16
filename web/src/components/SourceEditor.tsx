import { flushSync } from 'react-dom'
import { MonacoCodeEditor, type MonacoCodeEditorProps } from 'minerva-design/monaco'
import * as monaco from 'monaco-editor/editor'
import 'monaco-editor/editor/browser/coreCommands.js'
import 'monaco-editor/features/bracketMatching/register.js'
import 'monaco-editor/features/clipboard/register.js'
import 'monaco-editor/features/comment/register.js'
import 'monaco-editor/features/codicon/register.js'
import 'monaco-editor/features/find/register.js'
import 'monaco-editor/features/folding/register.js'
import 'monaco-editor/features/linesOperations/register.js'
import 'monaco-editor/features/multicursor/register.js'
import 'monaco-editor/features/wordOperations/register.js'
import 'monaco-editor/languages/definitions/rust/register.js'
import 'monaco-editor/languages/definitions/python/register.js'
import 'monaco-editor/languages/definitions/go/register.js'
import 'monaco-editor/languages/definitions/shell/register.js'
import 'monaco-editor/languages/definitions/typescript/register.js'
import 'monaco-editor/languages/definitions/javascript/register.js'
import 'monaco-editor/languages/definitions/markdown/register.js'
import 'monaco-editor/languages/definitions/yaml/register.js'
import 'monaco-editor/languages/definitions/xml/register.js'
import 'monaco-editor/languages/definitions/css/register.js'
import 'monaco-editor/languages/definitions/java/register.js'
import 'monaco-editor/languages/definitions/dockerfile/register.js'
import 'monaco-editor/languages/definitions/sql/register.js'
import 'monaco-editor/languages/definitions/html/register.js'
import 'monaco-editor/languages/definitions/ruby/register.js'
import 'monaco-editor/languages/definitions/php/register.js'
import 'monaco-editor/languages/definitions/cpp/register.js'

globalThis.MonacoEnvironment = {
  getWorker: () => new Worker(new URL('monaco-editor/editor/editor.worker.js', import.meta.url), { type: 'module' }),
}

type Props = Pick<MonacoCodeEditorProps, 'value' | 'onChange' | 'label' | 'disabled'> & { path: string }

export default function SourceEditor({ path, onChange, ...props }: Props) {
  const file = path.split('/').pop() ?? ''
  const language = monaco.languages.getLanguages().find(l =>
    l.filenames?.includes(file) || l.extensions?.some(ext => file.toLowerCase().endsWith(ext))
  )?.id
  // Commit each external Monaco edit before a stale controlled value can replace the next keystroke.
  return <MonacoCodeEditor {...props} monaco={monaco} language={language ?? 'plaintext'} height={480}
    onChange={text => flushSync(() => onChange(text))} />
}
