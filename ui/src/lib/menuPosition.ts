/** Keeps a right-click menu inside the window, and left of `right` (a web page there would cover it). */
export function menuPosition(
  menu: { x: number; y: number },
  width: number,
  height: number,
  right = window.innerWidth
): { left: number; top: number } {
  return {
    left: Math.max(4, Math.min(menu.x, right - width - 4)),
    top: Math.max(4, Math.min(menu.y, window.innerHeight - height - 4))
  }
}
