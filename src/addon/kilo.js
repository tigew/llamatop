// Written by llamatop (llamatop --connect). Remove it with: llamatop --disconnect NAME
// Shows the output of running commands on the Live tab of llamatop. It does nothing while llamatop
// is not open. The text goes to a file in memory that only you can read, and is gone with the command.
import { statSync, unlinkSync, writeFileSync } from "node:fs";

const HARNESS = "%NAME%";
const dir = process.env.XDG_RUNTIME_DIR && process.env.XDG_RUNTIME_DIR + "/llamatop";
const MOST = 32000;
const open = new Map();
let count = 0;

function watched() {
  try {
    return !!dir && Date.now() - statSync(dir + "/watching").mtimeMs < 6000;
  } catch {
    return false;
  }
}

function write(c) {
  clearTimeout(c.timer);
  c.timer = undefined;
  if (!watched()) return;
  try {
    c.last = Date.now();
    const from = Math.max(0, c.text.length - MOST);
    let cut = 0;
    for (let i = c.text.indexOf("\n"); i >= 0 && i < from; i = c.text.indexOf("\n", i + 1)) cut++;
    const v = { harness: HARNESS, session: c.session, command: c.command, start: c.start, end: c.end, failed: c.failed, cut, text: c.text.slice(from) };
    writeFileSync(c.file, JSON.stringify(v), { mode: 0o600 });
    c.written = true;
  } catch {}
}

export const Llamatop = async () => ({
  event: async ({ event }) => {
    const p = event?.type === "message.part.updated" && event.properties?.part;
    if (!dir || !p || p.type !== "tool" || typeof p.state?.input?.command !== "string") return;
    const s = p.state;
    const id = p.sessionID + " " + p.callID;
    let c = open.get(id);
    if (s.status === "running") {
      if (!c) {
        c = { command: s.input.command, session: p.sessionID, start: Date.now(), text: "", last: 0, file: `${dir}/${process.pid}-${++count}.json` };
        open.set(id, c);
      }
      c.text = s.metadata?.output ?? c.text;
      if (!c.timer) c.timer = setTimeout(() => write(c), Math.max(0, 100 - (Date.now() - c.last)));
    } else if (c && (s.status === "completed" || s.status === "error")) {
      open.delete(id);
      c.text = s.metadata?.output || s.output || c.text;
      c.end = Date.now();
      c.failed = s.status === "error" || (s.metadata?.exit ?? 0) !== 0;
      write(c);
      if (!c.written) return;
      const t = setTimeout(() => {
        try {
          unlinkSync(c.file);
        } catch {}
      }, 1500);
      t?.unref?.();
    }
  },
});
