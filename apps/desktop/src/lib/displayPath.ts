// Preserve the exact host path for IPC. Device and volume namespaces are not
// ordinary drive paths and have no equivalent abbreviated display spelling.
export function displayPath(path: string): string {
  if (path.startsWith("\\\\?\\UNC\\")) return "\\\\" + path.slice(8);
  if (path.startsWith("\\\\?\\") && /^[a-z]:\\/i.test(path.slice(4))) return path.slice(4);
  return path;
}
