// The Rust program downloads a page and asks for its article here.
import { ipcRenderer } from './bridge'

ipcRenderer.on('extract', (_event: unknown, job: { job: number; url: string; html: string }) => {
  // Loaded only when an article is saved: these libraries are large.
  import('./extractArticle')
    .then(({ extractArticle }) => extractArticle(job.html, job.url))
    .then(
      (article) => ipcRenderer.send('extract:done', job.job, article, null),
      (error: Error) => ipcRenderer.send('extract:done', job.job, null, error.message)
    )
})
