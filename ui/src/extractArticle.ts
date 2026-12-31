// Turns a downloaded page into a readable article. Same libraries and steps as the original app, on the
// browser's own HTML parser. The parsed page is never shown: its scripts do not run and nothing is loaded.
import { Readability } from '@mozilla/readability'
import DOMPurify from 'dompurify'
import hljsLibrary from 'highlight.js'

type Hljs = typeof hljsLibrary

// Common short "language badge" words some sites (e.g. MDN) place as a standalone
// element right before a code block instead of a real class hint. Kept tight and
// exact-match-only so ordinary prose (e.g. a paragraph that just says "SQL") is
// never mistaken for a label - see below, we also require it to be the ENTIRE
// content of a childless element directly touching the <pre>.
const LANGUAGE_LABELS = new Set([
  'js',
  'javascript',
  'jsx',
  'ts',
  'typescript',
  'tsx',
  'css',
  'scss',
  'less',
  'html',
  'htm',
  'json',
  'bash',
  'shell',
  'sh',
  'zsh',
  'python',
  'py',
  'sql',
  'java',
  'kotlin',
  'swift',
  'c',
  'cpp',
  'c++',
  'csharp',
  'c#',
  'go',
  'golang',
  'rust',
  'php',
  'ruby',
  'rb',
  'yaml',
  'yml',
  'xml',
  'plaintext',
  'text',
  'txt',
  'markdown',
  'md'
])

/**
 * Colors code blocks at save time (baked in as static <span class="hljs-...">
 * markup) and consumes stray language-badge labels (e.g. a floating "js" line
 * right before a <pre>) into the block's language class instead of leaving
 * them as visible clutter.
 */
function highlightCodeBlocks(html: string, hljs: Hljs): string {
  const document = new DOMParser().parseFromString(`<body>${html}</body>`, 'text/html')

  for (const pre of Array.from(document.querySelectorAll('pre'))) {
    let languageHint: string | null = null

    const prev = pre.previousElementSibling
    if (prev) {
      const text = (prev.textContent ?? '').trim().toLowerCase()
      if (text && LANGUAGE_LABELS.has(text)) {
        languageHint = text
        prev.remove()
      }
    }

    const codeEl = pre.querySelector('code') ?? pre
    if (!languageHint) {
      const classHint = Array.from(codeEl.classList).find((c) => /^(language|lang)-/.test(c))
      if (classHint) languageHint = classHint.replace(/^(language|lang)-/, '')
    }

    const code = codeEl.textContent ?? ''
    if (!code.trim()) continue

    let highlighted: { value: string; language?: string }
    try {
      highlighted =
        languageHint && hljs.getLanguage(languageHint)
          ? hljs.highlight(code, { language: languageHint })
          : hljs.highlightAuto(code)
    } catch {
      continue
    }

    const newCode = document.createElement('code')
    newCode.className = `hljs${highlighted.language ? ` language-${highlighted.language}` : ''}`
    newCode.innerHTML = highlighted.value

    pre.innerHTML = ''
    pre.appendChild(newCode)
  }

  return document.body.innerHTML
}

export interface ExtractedArticle {
  title: string | null
  author: string | null
  contentHtml: string | null
  contentText: string | null
  images: string[]
}

function parsePage(html: string, url: string): Document {
  const page = new DOMParser().parseFromString(html, 'text/html')
  // Relative links belong to the article's site, not to this app's page.
  const base = page.querySelector('base[href]')?.getAttribute('href')
  let baseUri = url
  try {
    if (base) baseUri = new URL(base, url).href
  } catch {
    // An invalid <base> counts as none.
  }
  Object.defineProperty(page, 'documentURI', { value: url })
  Object.defineProperty(page, 'baseURI', { value: baseUri })
  return page
}

export function extractArticle(html: string, url: string): ExtractedArticle {
  const result = new Readability(parsePage(html, url)).parse()
  if (!result || !result.content) {
    throw new Error('Could not extract readable content from this page')
  }

  let content = result.content
  try {
    content = highlightCodeBlocks(result.content, hljsLibrary)
  } catch {
    // Fall back to unhighlighted content rather than failing the whole save.
  }

  const contentHtml = DOMPurify.sanitize(content, {
    FORBID_TAGS: ['script', 'style', 'iframe', 'object', 'embed', 'form'],
    FORBID_ATTR: ['style']
  })

  // Read from the parsed page, so "&amp;" in an address is a plain "&".
  const images = new DOMParser().parseFromString(contentHtml, 'text/html').querySelectorAll('img[src]')

  return {
    title: result.title || null,
    author: result.byline || null,
    contentHtml,
    contentText: result.textContent || null,
    images: Array.from(images, (img) => img.getAttribute('src') ?? '').filter(Boolean)
  }
}
