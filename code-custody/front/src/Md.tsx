import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import type { Components } from "react-markdown";
import { CopyButton } from "./Copy";

// Tailwind-styled element overrides for react-markdown. Goal: looks like
// thoughtful prose, not GitHub README. Tighter line-height, smaller headings,
// inline code with subtle background, code blocks with copy button.
const components: Components = {
  p: ({ children }) => (
    <p className="text-[12.5px] leading-relaxed text-zinc-700 dark:text-zinc-300 mb-2 last:mb-0">
      {children}
    </p>
  ),
  ul: ({ children }) => (
    <ul className="list-disc list-outside pl-5 mb-2 last:mb-0 space-y-1 text-[12.5px] leading-relaxed text-zinc-700 dark:text-zinc-300">
      {children}
    </ul>
  ),
  ol: ({ children }) => (
    <ol className="list-decimal list-outside pl-5 mb-2 last:mb-0 space-y-1 text-[12.5px] leading-relaxed text-zinc-700 dark:text-zinc-300">
      {children}
    </ol>
  ),
  li: ({ children }) => <li className="marker:text-zinc-400">{children}</li>,
  h1: ({ children }) => (
    <h3 className="text-[13px] font-semibold mt-3 mb-1 text-zinc-900 dark:text-zinc-100">
      {children}
    </h3>
  ),
  h2: ({ children }) => (
    <h3 className="text-[13px] font-semibold mt-3 mb-1 text-zinc-900 dark:text-zinc-100">
      {children}
    </h3>
  ),
  h3: ({ children }) => (
    <h3 className="text-[12.5px] font-semibold mt-2 mb-1 text-zinc-900 dark:text-zinc-100">
      {children}
    </h3>
  ),
  strong: ({ children }) => (
    <strong className="font-semibold text-zinc-900 dark:text-zinc-100">
      {children}
    </strong>
  ),
  em: ({ children }) => <em className="italic">{children}</em>,
  a: ({ href, children }) => (
    <a
      href={href}
      target="_blank"
      rel="noreferrer"
      className="text-zinc-900 dark:text-zinc-100 underline underline-offset-2 decoration-zinc-300 dark:decoration-zinc-700 hover:decoration-zinc-700 dark:hover:decoration-zinc-300"
    >
      {children}
    </a>
  ),
  code({ className, children, ...props }) {
    const isBlock = (props as { node?: { position?: { start: { column: number } } } }).node?.position?.start.column === 1;
    const text = String(children).replace(/\n$/, "");
    if (isBlock) {
      return (
        <CodeBlock language={className?.replace("language-", "")} code={text} />
      );
    }
    return (
      <code className="rounded px-1 py-[1px] bg-zinc-100 dark:bg-zinc-800 text-[11.5px] font-mono text-zinc-800 dark:text-zinc-200">
        {children}
      </code>
    );
  },
  pre: ({ children }) => <>{children}</>,
  hr: () => <hr className="border-zinc-200 dark:border-zinc-800 my-3" />,
  blockquote: ({ children }) => (
    <blockquote className="border-l-2 border-zinc-300 dark:border-zinc-700 pl-3 text-[12.5px] italic text-zinc-600 dark:text-zinc-400 mb-2 last:mb-0">
      {children}
    </blockquote>
  ),
};

function CodeBlock({ language, code }: { language?: string; code: string }) {
  return (
    <div className="relative group my-2">
      <pre className="bg-zinc-50 dark:bg-zinc-950 border border-zinc-200/70 dark:border-zinc-800 rounded-md p-3 pr-16 text-[11.5px] font-mono text-zinc-800 dark:text-zinc-200 overflow-x-auto whitespace-pre-wrap leading-relaxed">
        <code>{code}</code>
      </pre>
      <div className="absolute top-2 right-2 flex items-center gap-1.5 opacity-0 group-hover:opacity-100 transition">
        {language && (
          <span className="text-[10px] font-mono text-zinc-400 uppercase tracking-wider">
            {language}
          </span>
        )}
        <CopyButton text={code} />
      </div>
    </div>
  );
}

export function Md({ children }: { children: string }) {
  return (
    <div>
      <ReactMarkdown remarkPlugins={[remarkGfm]} components={components}>
        {children}
      </ReactMarkdown>
    </div>
  );
}
