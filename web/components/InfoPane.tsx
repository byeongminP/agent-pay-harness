import { usePresence } from "./presence";
import { ShieldOff, ShieldOn } from "./icons";

export function InfoPane({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { mounted, leaving } = usePresence(open, 200);
  if (!mounted) return null;
  return (
    <div className={leaving ? "layer leaving" : "layer"}>
      <button className="scrim" type="button" aria-label="Close info" onClick={onClose} />
      <div className="pane" role="dialog" aria-label="Agent Pay Harness">
        <div className="ph">
          <h2>Agent Pay Harness</h2>
        </div>
        <div className="sk">
          <div className="ph-tag">Placeholder</div>
          <div className="bar" style={{ width: "92%" }} />
          <div className="bar" style={{ width: "84%" }} />
          <div className="bar" style={{ width: "70%" }} />
          <div className="bar" style={{ width: "80%" }} />
        </div>
        <div className="sk flow-sk">
          <div className="ph-tag">Placeholder</div>
          <div className="fbar" />
          <div className="fbar" />
          <div className="fbar" />
          <div className="fbar" />
          <div className="fbar" />
        </div>
        <h4>Pipelines</h4>
        <div className="ab">
          <div>
            <ShieldOff size={20} />
            <span>
              <b>Unprotected</b>
              <br />
              Matches agent&apos;s order
            </span>
          </div>
          <div>
            <ShieldOn size={20} />
            <span>
              <b>Protected</b>
              <br />
              Matches signed cart
            </span>
          </div>
        </div>
      </div>
    </div>
  );
}
