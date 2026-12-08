#!/usr/bin/env node
/**
 * Syncs DuckPack's plain GitHub-flavored Markdown docs from ../docs/*.md into
 * website/src/content/docs/guides/ so ../docs/ remains the single source of truth.
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const websiteRoot = path.resolve(__dirname, '..');
const repoRoot = path.resolve(websiteRoot, '..');
const docsSourceDir = path.join(repoRoot, 'docs');
const guidesDestDir = path.join(websiteRoot, 'src', 'content', 'docs', 'guides');
const publicDir = path.join(websiteRoot, 'public');
const srcAssetsDir = path.join(websiteRoot, 'src', 'assets');

const BASE_PATH = '/duckpack';

fs.mkdirSync(guidesDestDir, { recursive: true });
fs.mkdirSync(publicDir, { recursive: true });
fs.mkdirSync(srcAssetsDir, { recursive: true });

// 1. Copy logo & docs/assets into public/ and src/assets/
const logoSrc = path.join(repoRoot, 'duckpack_logo.png');
if (fs.existsSync(logoSrc)) {
  fs.copyFileSync(logoSrc, path.join(publicDir, 'duckpack_logo.png'));
  fs.copyFileSync(logoSrc, path.join(srcAssetsDir, 'duckpack_logo.png'));
}

const docsAssetsSrc = path.join(docsSourceDir, 'assets');
const publicAssetsDest = path.join(publicDir, 'assets');
if (fs.existsSync(docsAssetsSrc)) {
  fs.mkdirSync(publicAssetsDest, { recursive: true });
  for (const entry of fs.readdirSync(docsAssetsSrc)) {
    const srcPath = path.join(docsAssetsSrc, entry);
    if (fs.statSync(srcPath).isFile()) {
      fs.copyFileSync(srcPath, path.join(publicAssetsDest, entry));
    }
  }
}

// Clean stale synced guides
for (const existing of fs.readdirSync(guidesDestDir)) {
  if (existing.endsWith('.md') || existing.endsWith('.mdx')) {
    fs.unlinkSync(path.join(guidesDestDir, existing));
  }
}

const yamlEscape = (str) => JSON.stringify(str.replace(/\s+/g, ' ').trim());

const stripInlineMarkdown = (str) =>
  str
    .replace(/`([^`]+)`/g, '$1')
    .replace(/\*\*([^*]+)\*\*/g, '$1')
    .replace(/\*([^*]+)\*/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .trim();

function transformMarkdown(raw, filename) {
  let content = raw.replace(/\r\n/g, '\n');

  // Remove top GitHub-only backlink `[← Docs Index](./index.md)`
  content = content.replace(/^\s*\[←\s*Docs Index\]\(\.\/index\.md\)\s*\n+/i, '');

  // Extract first H1 heading as Starlight frontmatter title and remove duplicate H1 from body
  let title = filename.replace(/\.md$/, '');
  const h1Match = content.match(/^#\s+(.+)\n+/);
  if (h1Match) {
    title = stripInlineMarkdown(h1Match[1]);
    content = content.slice(h1Match[0].length);
  }

  // Extract first non-empty plain paragraph as meta description
  let description = `DuckPack documentation: ${title}`;
  for (const para of content.split(/\n{2,}/)) {
    const trimmed = para.trim();
    if (
      trimmed &&
      !trimmed.startsWith('#') &&
      !trimmed.startsWith('```') &&
      !trimmed.startsWith('|') &&
      !trimmed.startsWith('---') &&
      !trimmed.startsWith('>') &&
      !trimmed.startsWith('![')
    ) {
      const cleaned = stripInlineMarkdown(trimmed);
      if (cleaned.length > 20) {
        description = cleaned.length > 175 ? `${cleaned.slice(0, 172)}...` : cleaned;
        break;
      }
    }
  }

  // Rewrite relative asset image links (`./assets/...` -> `/duckpack/assets/...`)
  content = content.replace(/\]\(\.\/assets\/([^)]+)\)/g, `](${BASE_PATH}/assets/$1)`);

  // Rewrite relative index link (`./index.md` -> `/duckpack/`)
  content = content.replace(/\]\(\.\/index\.md(#[^)]*)?\)/g, (_, hash) => `](${BASE_PATH}/${hash ?? ''})`);

  // Rewrite relative doc links (`./foo.md` or `./foo.md#anchor` -> `/duckpack/guides/foo/...`)
  content = content.replace(
    /\]\(\.\/([a-z0-9-]+)\.md(#[^)]*)?\)/gi,
    (_, slug, hash) => `](${BASE_PATH}/guides/${slug}/${hash ?? ''})`
  );

  // Encode fenced ```mermaid blocks as single-line base64 data attributes so CommonMark
  // blank-line / indented-code rules can never split or mangle Mermaid diagram syntax.
  content = content.replace(/```mermaid\n([\s\S]*?)```/g, (_, diagram) => {
    const b64 = Buffer.from(diagram.trim(), 'utf8').toString('base64');
    return `<div class="dp-mermaid-box" data-mermaid-b64="${b64}"></div>`;
  });

  // Normalize code-fence language tags not bundled in Expressive Code (e.g. gitignore -> text)
  content = content.replace(/^```gitignore\s*$/gm, '```text');

  // Replace raw LaTeX-style $O(N^2)$ with crisp inline code
  content = content.replace(/\$O\(N\^2\)\$/g, '`O(N²)`');

  const frontmatter = [
    '---',
    `title: ${yamlEscape(title)}`,
    `description: ${yamlEscape(description)}`,
    `editUrl: "https://github.com/Benjas86/duckpack/edit/main/docs/${filename}"`,
    '---',
    '',
  ].join('\n');

  return frontmatter + content;
}

let syncedCount = 0;
for (const entry of fs.readdirSync(docsSourceDir)) {
  if (!entry.endsWith('.md') || entry === 'index.md') continue;
  const raw = fs.readFileSync(path.join(docsSourceDir, entry), 'utf8');
  const transformed = transformMarkdown(raw, entry);
  fs.writeFileSync(path.join(guidesDestDir, entry), transformed, 'utf8');
  syncedCount += 1;
}

console.log(`[sync-docs] Synced ${syncedCount} guides from ../docs/ into src/content/docs/guides/`);
