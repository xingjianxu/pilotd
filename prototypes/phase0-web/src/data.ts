export type FlowRow = {
  id: string;
  proto: "TCP" | "UDP";
  state: "ESTABLISHED" | "TIME_WAIT" | "SYN_SENT" | "UNREPLIED";
  src: string;
  dst: string;
  srcPort: number;
  dstPort: number;
  natSrc: string;
  ageSecs: number;
};

const STATES: FlowRow["state"][] = ["ESTABLISHED", "TIME_WAIT", "SYN_SENT", "UNREPLIED"];

export function generateSnapshot(seq: number, count = 2000): FlowRow[] {
  const rows: FlowRow[] = new Array(count);
  for (let i = 0; i < count; i++) {
    const isTcp = (i + seq) % 4 !== 0;
    const clientOctet = (i % 200) + 10;
    const dstOctet = ((i * 7 + seq) % 240) + 1;
    rows[i] = {
      id: `${i}-${seq}`,
      proto: isTcp ? "TCP" : "UDP",
      state: isTcp ? STATES[(i + seq) % 3] : "UNREPLIED",
      src: `192.168.10.${clientOctet}`,
      dst: `198.51.100.${dstOctet}`,
      srcPort: 20000 + ((i * 13 + seq) % 40000),
      dstPort: isTcp ? (i % 2 === 0 ? 443 : 80) : 53,
      natSrc: `203.0.113.10:${30000 + (i % 30000)}`,
      ageSecs: ((i + seq * 3) % 3600),
    };
  }
  return rows;
}

export function generateSeries(points: number, startSec: number, stepSec: number): [number[], number[], number[]] {
  const ts = new Array<number>(points);
  const a = new Array<number>(points);
  const b = new Array<number>(points);
  for (let i = 0; i < points; i++) {
    ts[i] = startSec + i * stepSec;
    a[i] = 45 + Math.sin(i / 17) * 28 + (i % 13) * 1.1;
    b[i] = 18 + Math.cos(i / 23) * 12 + (i % 9) * 0.7;
  }
  return [ts, a, b];
}
