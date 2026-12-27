const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];

export function formatBytes(value: number, perSecond = false): string {
  if (!Number.isFinite(value)) return "—";
  let index = 0;
  let magnitude = Math.abs(value);
  while (index < units.length - 1 && magnitude >= 1024) {
    magnitude /= 1024;
    index++;
  }
  const digits = magnitude < 10 ? 2 : 1;
  let rounded = Number(magnitude.toFixed(digits));
  if (rounded >= 1024 && index < units.length - 1) {
    index++;
    rounded = 1;
  }
  const number = magnitude > 0 && !rounded ? "<0.01" : String(rounded);
  return `${value < 0 ? "−" : ""}${number} ${units[index]}${perSecond ? "/s" : ""}`;
}

export function formatSpeed(value: number | null): string {
  return value == null ? "—" : formatBytes(value, true);
}
