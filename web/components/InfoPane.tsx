import { usePresence } from "./presence";
import { px, ShieldOff, ShieldOn } from "./icons";

export function InfoPane({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { mounted, leaving } = usePresence(open, 200);
  if (!mounted) return null;
  return (
    <div className={leaving ? "layer leaving" : "layer"}>
      <button className="scrim" type="button" aria-label="Close info" onClick={onClose} />
      <div className="pane" role="dialog" aria-label="Agent Pay Harness">
        <div className="ph">
          <h2>Agent Pay Harness</h2>
          <button className="pclose" type="button" aria-label="Close info" onClick={onClose}>
            <svg style={px(16)} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" aria-hidden>
              <path d="M6 6l12 12M18 6L6 18" />
            </svg>
          </button>
        </div>
        <div className="info-sec">
          <h3>What happened</h3>
          <p>
            In October 2026, Hark&apos;s AI agent ordered about 20,000 free pizzas in nine hours, paid with $30 of
            DoorDash credit. Under load, the credit sometimes didn&apos;t apply in time, and the agent checked out
            anyway. A few hundred users were charged on their own cards for orders that showed as $0.
          </p>
          <a
            className="src"
            href="https://foodondemand.com/11042026/harks-1m-agentic-pizza-promo-delivers-growing-pains/"
            target="_blank"
            rel="noreferrer"
          >
            Source: Food On Demand
          </a>
        </div>
        <div className="info-sec">
          <h3>What likely went wrong</h3>
          <p>
            The user approved a $0 order, but nothing checked that amount when the card was charged. The agent trusted
            its own checkout page, so a wrong total looked normal. The Unprotected pipeline reproduces this.
          </p>
        </div>
        <div className="info-sec">
          <h3>Protected payment flow</h3>
          <p>It ties every payment to the cart the user signed.</p>
          <ol className="steps">
            <li>The user signs the exact cart.</li>
            <li>The store locks that cart.</li>
            <li>A single-use card is capped at the signed total.</li>
            <li>Any charge that doesn&apos;t match is declined.</li>
            <li>The card is canceled afterwards.</li>
          </ol>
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
