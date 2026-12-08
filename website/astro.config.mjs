import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

export default defineConfig({
  site: 'https://benjas86.github.io',
  base: '/duckpack',
  integrations: [
    starlight({
      title: 'DuckPack',
      description:
        'Declarative Schema Management, Interactive Terminal IDE, Multi-Catalog Workspaces, and DuckLake Lakehouse tooling for DuckDB v2.0.',
      logo: {
        src: './src/assets/duckpack_logo.png',
        alt: 'DuckPack Logo',
      },
      favicon: '/duckpack_logo.png',
      social: {
        github: 'https://github.com/Benjas86/duckpack',
      },
      editLink: {
        baseUrl: 'https://github.com/Benjas86/duckpack/edit/main/docs/',
      },
      components: {
        Footer: './src/components/DuckPackFooter.astro',
      },
      customCss: [
        './src/styles/duckpack-tui.css',
      ],
      expressiveCode: {
        themes: ['github-dark-default', 'github-light-default'],
        styleOverrides: {
          borderRadius: '6px',
          borderColor: '#253145',
          codeFontFamily: "'JetBrains Mono', 'Fira Code', ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace",
        },
      },
      head: [
        {
          tag: 'link',
          attrs: {
            rel: 'preconnect',
            href: 'https://fonts.googleapis.com',
          },
        },
        {
          tag: 'link',
          attrs: {
            rel: 'preconnect',
            href: 'https://fonts.gstatic.com',
            crossorigin: true,
          },
        },
        {
          tag: 'link',
          attrs: {
            rel: 'stylesheet',
            href: 'https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600;700&family=JetBrains+Mono:ital,wght@0,400;0,500;0,600;0,700;1,400&display=swap',
          },
        },
        {
          tag: 'script',
          attrs: { type: 'module' },
          content: `
            const decodeB64Utf8 = (b64) => {
              const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
              return new TextDecoder('utf-8').decode(bytes);
            };
            const renderMermaid = async () => {
              const boxes = document.querySelectorAll('.dp-mermaid-box[data-mermaid-b64]');
              if (!boxes.length) return;
              const { default: mermaid } = await import('https://cdn.jsdelivr.net/npm/mermaid@11/dist/mermaid.esm.min.mjs');
              const isLight = document.documentElement.dataset.theme === 'light';
              mermaid.initialize({
                startOnLoad: false,
                theme: isLight ? 'default' : 'dark',
                themeVariables: isLight ? {
                  primaryColor: '#e0f2fe',
                  primaryBorderColor: '#0284c7',
                  lineColor: '#475569',
                } : {
                  darkMode: true,
                  background: '#10141c',
                  primaryColor: '#172130',
                  primaryTextColor: '#e2e8f0',
                  primaryBorderColor: '#22d3ee',
                  lineColor: '#38bdf8',
                  secondaryColor: '#1e293b',
                  tertiaryColor: '#0f172a',
                  fontFamily: 'JetBrains Mono, monospace',
                },
              });
              const nodes = [];
              boxes.forEach((box) => {
                const pre = document.createElement('pre');
                pre.className = 'mermaid';
                pre.textContent = decodeB64Utf8(box.getAttribute('data-mermaid-b64') || '');
                box.replaceChildren(pre);
                nodes.push(pre);
              });
              await mermaid.run({ nodes });
            };
            if (document.readyState === 'loading') {
              document.addEventListener('DOMContentLoaded', renderMermaid);
            } else {
              renderMermaid();
            }
            new MutationObserver(() => renderMermaid()).observe(document.documentElement, {
              attributes: true,
              attributeFilter: ['data-theme'],
            });
          `,
        },
      ],
      sidebar: [
        {
          label: 'Start Here',
          items: [
            { label: 'Getting Started', slug: 'guides/getting-started' },
            { label: 'Declarative Projects', slug: 'guides/declarative-projects' },
            { label: 'Terminal IDE (explore)', slug: 'guides/terminal-ide', badge: { text: 'TUI', variant: 'tip' } },
          ],
        },
        {
          label: 'Workspaces & Lakehouses',
          items: [
            { label: 'Workspace & duckpack.toml', slug: 'guides/workspace-and-configuration' },
            { label: 'DuckLake Lakehouse', slug: 'guides/ducklake' },
            { label: 'Quack Server & RBAC', slug: 'guides/quack-and-rbac' },
            { label: 'External DBs & Cloud', slug: 'guides/external-databases' },
          ],
        },
        {
          label: 'Ecosystem & Operations',
          items: [
            { label: 'Python & Notebooks', slug: 'guides/python-and-notebooks' },
            { label: 'CI/CD & Deployment', slug: 'guides/cicd-and-deployment' },
            { label: 'CLI Reference', slug: 'guides/cli-reference' },
            { label: 'Architecture', slug: 'guides/architecture' },
          ],
        },
      ],
    }),
  ],
});
