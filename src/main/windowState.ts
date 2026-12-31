import { app, screen, type BrowserWindow, type Rectangle } from 'electron'
import { readFileSync, writeFileSync } from 'fs'
import { join } from 'path'

const SAVE_DELAY_MS = 300
// How much of the title bar must be on a screen for the window to be draggable.
const MIN_REACHABLE_WIDTH = 100
const MIN_REACHABLE_HEIGHT = 30
// Snapped windows sit a few pixels past the screen edge (invisible borders).
const EDGE_TOLERANCE = 16
// With fractional display scaling (e.g. 125%), Windows reports bounds a few
// pixels off from what was set. Saving those would grow the window every launch.
const ROUNDING_TOLERANCE = 8

interface SavedState {
  x?: number
  y?: number
  width: number
  height: number
  isMaximized: boolean
  isFullScreen: boolean
}

export interface WindowState {
  /** Pass to the BrowserWindow constructor. No x/y means "center it". */
  bounds: Partial<Rectangle> & { width: number; height: number }
  /** Saves the window's size and position whenever they change. */
  track: (win: BrowserWindow) => void
  /**
   * Re-applies maximized/full screen. Call only when the window should appear:
   * on Windows, maximizing a hidden window shows it.
   */
  restoreMode: (win: BrowserWindow) => void
}

function readState(filePath: string): Partial<SavedState> {
  try {
    const parsed: unknown = JSON.parse(readFileSync(filePath, 'utf8'))
    return parsed && typeof parsed === 'object' ? parsed : {}
  } catch {
    return {}
  }
}

function isReachable({ x, y, width }: Rectangle): boolean {
  return screen.getAllDisplays().some(({ workArea }) => {
    const visibleWidth = Math.min(x + width, workArea.x + workArea.width) - Math.max(x, workArea.x)
    return (
      visibleWidth >= MIN_REACHABLE_WIDTH &&
      y >= workArea.y - EDGE_TOLERANCE &&
      y <= workArea.y + workArea.height - MIN_REACHABLE_HEIGHT
    )
  })
}

function isRoundingNoise(saved: Partial<Rectangle>, current: Rectangle): boolean {
  return (['x', 'y', 'width', 'height'] as const).every(
    (key) => Math.abs((saved[key] ?? Infinity) - current[key]) <= ROUNDING_TOLERANCE
  )
}

export function loadWindowState(
  fileName: string,
  defaults: { width: number; height: number }
): WindowState {
  const filePath = join(app.getPath('userData'), fileName)
  const saved = readState(filePath)

  const hasSize =
    Number.isInteger(saved.width) &&
    Number.isInteger(saved.height) &&
    saved.width! > 0 &&
    saved.height! > 0
  const size = hasSize ? { width: saved.width!, height: saved.height! } : defaults

  let bounds: WindowState['bounds']
  if (
    hasSize &&
    Number.isInteger(saved.x) &&
    Number.isInteger(saved.y) &&
    isReachable({ x: saved.x!, y: saved.y!, ...size })
  ) {
    bounds = { x: saved.x!, y: saved.y!, ...size }
  } else {
    // Its monitor is gone: keep the size where it fits, and center it.
    const { workArea } = screen.getPrimaryDisplay()
    bounds = {
      width: Math.min(size.width, workArea.width),
      height: Math.min(size.height, workArea.height)
    }
  }

  const state: SavedState = {
    ...bounds,
    isMaximized: saved.isMaximized === true,
    isFullScreen: saved.isFullScreen === true
  }

  function track(win: BrowserWindow): void {
    let timer: NodeJS.Timeout | null = null

    function save(): void {
      if (!timer) return
      clearTimeout(timer)
      timer = null
      try {
        writeFileSync(filePath, JSON.stringify(state))
      } catch (error) {
        console.error('Failed to save window state:', error)
      }
    }

    function capture(): void {
      // Hidden/minimized windows report values the user never chose.
      if (win.isDestroyed() || !win.isVisible() || win.isMinimized()) return
      state.isMaximized = win.isMaximized()
      state.isFullScreen = win.isFullScreen()
      // getNormalBounds() gives the pre-snap size for a snapped window, so it is
      // only used while maximized/full screen.
      const current =
        state.isMaximized || state.isFullScreen ? win.getNormalBounds() : win.getBounds()
      if (!isRoundingNoise(state, current)) Object.assign(state, current)
      if (timer) clearTimeout(timer)
      timer = setTimeout(save, SAVE_DELAY_MS)
    }

    win.on('resize', capture)
    win.on('move', capture)
    win.on('maximize', capture)
    win.on('unmaximize', capture)
    win.on('enter-full-screen', capture)
    win.on('leave-full-screen', capture)
    win.on('close', capture)
    win.on('closed', save)
  }

  function restoreMode(win: BrowserWindow): void {
    // Uses the saved values, not state: showing the window can already have
    // triggered capture() while it was still in its normal size.
    if (saved.isMaximized) win.maximize()
    if (saved.isFullScreen) win.setFullScreen(true)
  }

  return { bounds, track, restoreMode }
}
