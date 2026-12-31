// Written by llamatop (llamatop --connect). Remove it with: llamatop --disconnect NAME
// Shows the output of running commands on the Live tab of llamatop. It does nothing while llamatop
// is not open. The text goes to a file in memory that only you can read, and is gone with the command.
import { statSync, unlinkSync, writeFileSync } from "node:fs";

const HARNESS = "%NAME%";
const dir = process.env.XDG_RUNTIME_DIR && process.env.XDG_RUNTIME_DIR + "/llamatop";
const MOST = 32000;
const open = new Map<string, any>();
let count = 0;

function watched(): boolean {
  try {
    return !!dir && Date.now() - statSync(dir + "/watching").mtimeMs < 6000;
  } catch {
    return false;
  }
}

function write(c: any) {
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

const textOf = (r: any) => (r?.content ?? []).map((x: any) => (x?.type === "text" ? x.text : "")).join("");

export default function (pi: any) {
  pi.on("tool_execution_start", (e: any, ctx: any) => {
    const command = e?.args?.command;
    if (!dir || typeof command !== "string") return;
    let session;
    try {
      session = ctx.sessionManager.getSessionId();
    } catch {}
    const c = { command, session, start: Date.now(), text: "", last: 0, file: `${dir}/${process.pid}-${++count}.json` };
    open.set(e.toolCallId, c);
    write(c);
  });
  pi.on("tool_execution_update", (e: any) => {
    const c = open.get(e?.toolCallId);
    if (!c) return;
    c.text = textOf(e.partialResult);
    if (!c.timer) c.timer = setTimeout(() => write(c), Math.max(0, 100 - (Date.now() - c.last)));
  });
  pi.on("tool_execution_end", (e: any) => {
    const c = open.get(e?.toolCallId);
    if (!c) return;
    open.delete(e.toolCallId);
    c.text = textOf(e.result) || c.text;
    c.end = Date.now();
    c.failed = !!e.isError;
    write(c);
    if (!c.written) return;
    const t: any = setTimeout(() => {
      try {
        unlinkSync(c.file);
      } catch {}
    }, 1500);
    t?.unref?.();
  });
}
