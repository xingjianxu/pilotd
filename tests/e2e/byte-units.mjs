import assert from "node:assert/strict";
import { formatBytes, formatSpeed } from "../../web/src/bytes.ts";

for (const [exponent, unit] of ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"].entries()) {
  const bytes = 1024 ** exponent;
  assert.equal(formatBytes(bytes), "1 " + unit);
  assert.equal(formatSpeed(1.25 * bytes), "1.25 " + unit + "/s");
}
assert.equal(formatSpeed(0), "0 B/s");
assert.equal(formatSpeed(null), "—");
assert.equal(formatBytes(NaN), "—");
assert.equal(formatSpeed(0.0001), "<0.01 B/s");
assert.equal(formatBytes(1024 ** 2 - 1), "1 MiB");
assert.equal(formatBytes(1023), "1023 B");
console.log("PASS adaptive byte and speed units");
