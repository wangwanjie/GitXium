/** Tells the desktop system from the browser. Phones and tablets have no download of their own. */
export function detectSystem(agent, touchPoints = 0) {
  // An iPad says that it is a Mac, but only the iPad has a touch screen
  if (/Android|iPhone|iPad/.test(agent) || (/Macintosh/.test(agent) && touchPoints > 1)) {
    return null;
  }
  if (/Windows/.test(agent)) {
    return "windows";
  }
  if (/Macintosh/.test(agent)) {
    return "mac";
  }
  return /Linux/.test(agent) ? "linux" : null;
}
