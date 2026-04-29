import { useState } from "react";
import { fetchInsights, type InsightsResponse } from "./api";
import {
  CardCIFailure,
  CardBlockedPR,
  CardRiskFiles,
  CardSkeleton,
} from "./Cards";

type FormState = {
  gitlab_url: string;
  token: string;
  project: string;
};

const DEFAULTS: FormState = {
  gitlab_url: "https://gitlab.com",
  token: "",
  project: "",
};

export default function App() {
  const [form, setForm] = useState<FormState>(DEFAULTS);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [data, setData] = useState<InsightsResponse | null>(null);

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    setLoading(true);
    setData(null);
    try {
      const out = await fetchInsights(form);
      setData(out);
    } catch (e: unknown) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  };

  return (
    <div className="min-h-screen text-zinc-900 dark:text-zinc-100">
      <header className="border-b border-zinc-200/70 dark:border-zinc-800 bg-white/70 dark:bg-zinc-950/70 backdrop-blur sticky top-0 z-10">
        <div className="max-w-5xl mx-auto px-6 py-4 flex items-center justify-between">
          <div className="flex items-center gap-3">
            <Logo />
            <div>
              <div className="text-sm font-semibold tracking-tight">code-forge</div>
              <div className="text-xs text-zinc-500">30 秒看见你的研发风险</div>
            </div>
          </div>
          <span className="text-[11px] uppercase tracking-widest text-zinc-400">
            demo · read-only
          </span>
        </div>
      </header>

      <main className="max-w-5xl mx-auto px-6 py-10">
        <h1 className="text-3xl font-semibold tracking-tight mb-2">
          连接 GitLab，30 秒后看见三条洞察
        </h1>
        <p className="text-zinc-500 mb-8 max-w-2xl">
          只读 token 即可。我们不会写入你的仓库，也不会保存你的代码。
          这只是一次只读扫描 + AI 解读，跑完就忘。
        </p>

        <Form
          form={form}
          setForm={setForm}
          loading={loading}
          onSubmit={submit}
        />

        {error && (
          <div className="mt-6 rounded-lg border border-red-200 dark:border-red-900 bg-red-50 dark:bg-red-950/40 px-4 py-3 text-sm text-red-700 dark:text-red-300">
            <div className="font-medium mb-1">扫描失败</div>
            <div className="font-mono text-xs whitespace-pre-wrap">{error}</div>
          </div>
        )}

        <section className="mt-10 grid grid-cols-1 lg:grid-cols-3 gap-5">
          {loading && (
            <>
              <CardSkeleton title="CI 失败诊断" />
              <CardSkeleton title="阻塞 PR 拆解" />
              <CardSkeleton title="风险文件提醒" />
            </>
          )}
          {data && (
            <>
              <CardCIFailure card={data.ci_failure} />
              <CardBlockedPR card={data.blocked_pr} />
              <CardRiskFiles card={data.risk_files} />
            </>
          )}
        </section>

        {data?.project && (
          <div className="mt-8 text-xs text-zinc-500">
            扫描了仓库{" "}
            <a
              className="underline underline-offset-2 hover:text-zinc-700 dark:hover:text-zinc-300"
              href={data.project.web_url}
              target="_blank"
              rel="noreferrer"
            >
              {data.project.path_with_ns}
            </a>{" "}
            · 生成于 {new Date(data.generated_at).toLocaleString("zh-CN")}
          </div>
        )}
      </main>

      <footer className="max-w-5xl mx-auto px-6 py-10 text-xs text-zinc-400">
        AI 默认开启 · 想长期用？1 小时迁移你们整个 GitLab 到我们这边。
      </footer>
    </div>
  );
}

function Form({
  form,
  setForm,
  loading,
  onSubmit,
}: {
  form: FormState;
  setForm: (f: FormState) => void;
  loading: boolean;
  onSubmit: (e: React.FormEvent) => void;
}) {
  return (
    <form
      onSubmit={onSubmit}
      className="rounded-xl border border-zinc-200 dark:border-zinc-800 bg-white dark:bg-zinc-900/40 p-5 shadow-sm grid grid-cols-1 sm:grid-cols-12 gap-3 items-end"
    >
      <Field
        className="sm:col-span-5"
        label="GitLab 实例"
        value={form.gitlab_url}
        onChange={(v) => setForm({ ...form, gitlab_url: v })}
        placeholder="https://gitlab.example.com"
      />
      <Field
        className="sm:col-span-4"
        label="项目 (ID 或 group/name)"
        value={form.project}
        onChange={(v) => setForm({ ...form, project: v })}
        placeholder="acme/payments"
        required
      />
      <Field
        className="sm:col-span-3"
        label="只读 Token"
        value={form.token}
        onChange={(v) => setForm({ ...form, token: v })}
        placeholder="glpat-xxxxxxxx"
        type="password"
        required
      />
      <button
        disabled={loading}
        className="sm:col-span-12 mt-1 inline-flex items-center justify-center gap-2 rounded-lg bg-zinc-900 dark:bg-zinc-100 dark:text-zinc-900 text-white px-4 py-2.5 text-sm font-medium hover:opacity-90 disabled:opacity-60 transition"
      >
        {loading ? (
          <>
            <Spinner /> 正在扫描…
          </>
        ) : (
          <>开始 30 秒扫描 →</>
        )}
      </button>
    </form>
  );
}

function Field({
  label,
  value,
  onChange,
  placeholder,
  className = "",
  type = "text",
  required,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  placeholder?: string;
  className?: string;
  type?: string;
  required?: boolean;
}) {
  return (
    <label className={`block ${className}`}>
      <span className="text-[11px] uppercase tracking-wider text-zinc-500 font-medium">
        {label}
      </span>
      <input
        type={type}
        required={required}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        className="mt-1 w-full rounded-md border border-zinc-200 dark:border-zinc-800 bg-zinc-50 dark:bg-zinc-950 px-3 py-2 text-sm font-mono outline-none focus:border-zinc-400 dark:focus:border-zinc-500 focus:ring-2 focus:ring-zinc-200 dark:focus:ring-zinc-800 transition"
      />
    </label>
  );
}

function Spinner() {
  return (
    <svg
      className="h-4 w-4 animate-spin"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
    >
      <circle cx="12" cy="12" r="10" className="opacity-25" />
      <path d="M4 12a8 8 0 0 1 8-8" className="opacity-75" />
    </svg>
  );
}

function Logo() {
  return (
    <div className="h-8 w-8 rounded-md bg-gradient-to-br from-zinc-900 to-zinc-700 dark:from-zinc-100 dark:to-zinc-300 flex items-center justify-center text-white dark:text-zinc-900 text-[11px] font-mono font-bold">
      cf
    </div>
  );
}
