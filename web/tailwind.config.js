/** @type {import('tailwindcss').Config} */
export default {
  content: ['./index.html', './src/**/*.{ts,tsx}'],
  theme: {
    extend: {
      fontFamily: {
        sans: [
          'Inter',
          'ui-sans-serif',
          'system-ui',
          '-apple-system',
          'Helvetica Neue',
          'Arial',
          'sans-serif',
        ],
        mono: [
          'JetBrains Mono',
          'ui-monospace',
          'SFMono-Regular',
          'Menlo',
          'Monaco',
          'Consolas',
          'monospace',
        ],
      },
      colors: {
        // Backed by CSS variables (see index.css). Toggle .light on <html>.
        bg: {
          DEFAULT: 'rgb(var(--c-bg) / <alpha-value>)',
          subtle:  'rgb(var(--c-bg-subtle) / <alpha-value>)',
          panel:   'rgb(var(--c-bg-panel) / <alpha-value>)',
          hover:   'rgb(var(--c-bg-hover) / <alpha-value>)',
        },
        line: {
          DEFAULT: 'rgb(var(--c-line) / <alpha-value>)',
          subtle:  'rgb(var(--c-line-subtle) / <alpha-value>)',
        },
        fg: {
          DEFAULT: 'rgb(var(--c-fg) / <alpha-value>)',
          muted:   'rgb(var(--c-fg-muted) / <alpha-value>)',
          subtle:  'rgb(var(--c-fg-subtle) / <alpha-value>)',
        },
        accent: {
          DEFAULT: 'rgb(var(--c-accent) / <alpha-value>)',
          muted:   'rgb(var(--c-accent-muted) / <alpha-value>)',
        },
      },
      borderRadius: {
        sm: '4px',
        DEFAULT: '6px',
        md: '8px',
        lg: '10px',
      },
    },
  },
  plugins: [],
}
