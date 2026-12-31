// Takes the place of Electron's ipcRenderer: messages to and from the Rust program.
type Listener = (event: unknown, ...args: never[]) => void

interface HostMessage {
  id?: number
  ok?: boolean
  value?: unknown
  event?: string
}

interface Host {
  postMessage: (message: unknown) => void
  addEventListener: (type: 'message', listener: (event: { data: HostMessage }) => void) => void
}

const host = (window as unknown as { chrome: { webview: Host } }).chrome.webview
const waiting = new Map<number, { resolve: (value: unknown) => void; reject: (e: Error) => void }>()
const listeners = new Map<string, Set<Listener>>()
let nextId = 1
let lastBounds = ''

host.addEventListener('message', ({ data }) => {
  if (data.event) {
    listeners.get(data.event)?.forEach((listener) => listener({}, data.value as never))
    return
  }
  const call = waiting.get(data.id ?? 0)
  if (!call) return
  waiting.delete(data.id ?? 0)
  if (data.ok) call.resolve(data.value)
  else call.reject(new Error(String(data.value)))
})

export const ipcRenderer = {
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  invoke: (channel: string, ...args: unknown[]): Promise<any> =>
    new Promise((resolve, reject) => {
      const id = nextId++
      waiting.set(id, { resolve, reject })
      host.postMessage({ id, channel, args })
    }),
  send: (channel: string, ...args: unknown[]): void => {
    // The page asks for this on every frame. Only a change is worth a message.
    if (channel === 'embed:setBounds') {
      const bounds = JSON.stringify(args)
      if (bounds === lastBounds) return
      lastBounds = bounds
    }
    host.postMessage({ channel, args })
  },
  on: (channel: string, listener: Listener): void => {
    if (!listeners.has(channel)) listeners.set(channel, new Set())
    listeners.get(channel)!.add(listener)
  },
  off: (channel: string, listener: Listener): void => {
    listeners.get(channel)?.delete(listener)
  }
}
