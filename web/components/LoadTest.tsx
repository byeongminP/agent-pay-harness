import type { ReactNode } from "react";
import type { FailureLog, LoadSnapshot } from "@/lib/model";
import { Chevron, PlayIcon, px, ShieldOff, ShieldOn } from "./icons";
import { LogCart } from "./ChatView";

export function LoadTest({
  load,
  logScenario,
  openFailure,
  notice,
  onBack,
  onRun,
  onScenario,
  onFailure,
}: {
  load: LoadSnapshot;
  logScenario: string | null;
  openFailure: number | null;
  notice: string | null;
  onBack: () => void;
  onRun: () => void;
  onScenario: (id: string) => void;
  onFailure: (index: number) => void;
}) {
  const running = load.phase === "running";
  const logs = logScenario ? (load.failuresByScenario?.[logScenario] ?? []).slice(0, 5) : [];
  return (
    <>
      <div className="col">
        <div className="hdr">
          <button className="back" type="button" aria-label="Back" onClick={onBack}>
            <svg style={px(18)} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
              <path d="M15 5l-7 7 7 7" />
            </svg>
          </button>
          <h1>Load test</h1>
        </div>
        <p className="desc2">Thousands of agent buys with simulated mistakes. Does each pipeline stop them?</p>
        <div className="ctl">
          <button className={running ? "run off" : "run"} type="button" onClick={onRun} disabled={running}>
            <PlayIcon />
            Run
          </button>
        </div>
        {load.live && load.total ? <LoadProgress done={load.completed ?? 0} total={load.total} /> : null}
        {notice ? <p className="load-notice">{notice}</p> : null}
        <div className="sec hero">
          <Hero label="Unprotected" icon={<ShieldOff size={18} />} value={load.unprotectedBad} meta={load.unprotectedMeta} />
          <Hero label="Protected" icon={<ShieldOn size={18} />} value={load.protectedBad} meta={load.protectedMeta} />
        </div>
        <div className="sec tbl">
          <div className="tr th">
            <div />
            <div className="tc"><ShieldOff size={15} /></div>
            <div className="tc"><ShieldOn size={15} /></div>
            <div />
          </div>
          {load.rows.map((row) => {
            const selected = logScenario === row.id;
            return (
              <button
                key={row.id}
                type="button"
                className={`tr${selected ? " hov sel" : ""}`}
                onClick={() => onScenario(row.id)}
              >
                <div className="nm">{row.name}</div>
                <div className="tc">{row.unprotected}</div>
                <div className="tc">{row.protected}</div>
                <Chevron dir={selected ? "left" : "right"} className={selected ? "chev on" : "chev"} />
              </button>
            );
          })}
        </div>
      </div>
      {logScenario ? (
        <div className="rp">
          {logs.map((log, index) => (
            <FailureCard
              key={`${log.time}-${log.run}-${index}`}
              log={log}
              open={openFailure === index}
              onToggle={() => onFailure(index)}
            />
          ))}
          <div className="rph">
            <span>Failures</span>
            <button className="rclose" type="button" aria-label="Close failure log" onClick={() => onScenario(logScenario)}>
              <svg style={px(16)} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" aria-hidden>
                <path d="M6 6l12 12M18 6L6 18" />
              </svg>
            </button>
          </div>
        </div>
      ) : null}
    </>
  );
}

function LoadProgress({ done, total }: { done: number; total: number }) {
  const pct = Math.max(0, Math.min(100, (done / total) * 100));
  return (
    <div className="progrow">
      <div className="prog" role="progressbar" aria-label="Runs completed" aria-valuemin={0} aria-valuemax={total} aria-valuenow={done}>
        <i style={{ width: `${pct}%` }} />
      </div>
      <div className="pcount">
        {done} / {total}
      </div>
    </div>
  );
}

function Hero({ label, icon, value, meta }: { label: string; icon: ReactNode; value: string; meta: string }) {
  return (
    <div className="hc">
      <div className="h">
        {icon}
        {label}
      </div>
      <div className="n">{value}</div>
      <div className="cap">bad buys</div>
      <div className="sub">{meta}</div>
    </div>
  );
}

function FailureCard({ log, open, onToggle }: { log: FailureLog; open: boolean; onToggle: () => void }) {
  const irreversible = log.irreversible ?? Boolean(log.approved);
  const row = (
    <>
      <span className="chip">{log.time}</span>
      <span className="fres">{log.summary}</span>
      <Chevron dir={open ? "down" : "right"} className="fchev" />
    </>
  );
  if (!open) {
    return (
      <button className="fc" type="button" onClick={onToggle}>
        {row}
      </button>
    );
  }
  return (
    <div className="fc open exp">
      <button className="frow" type="button" onClick={onToggle}>
        {row}
      </button>
      <div className="log">
        <div className="loghd">
          <span>{log.armLabel} · run {log.run}</span>
          {log.simulated ? <span className="sim">simulated</span> : null}
        </div>
        <div className="user">{log.prompt}</div>
        <div className="bub">Your cart</div>
        <LogCart />
        <div className="bub">{log.explanation}</div>
        {irreversible && log.approved ? (
          <div className="card red">
            <div className="t">
              <span>Approved · {log.approved}</span>
              <span className="tag">Bad buy</span>
            </div>
          </div>
        ) : (
          <div className={irreversible ? "card red" : "card amb"}>
            <div className="t">{log.blocked || log.summary}</div>
          </div>
        )}
      </div>
    </div>
  );
}
