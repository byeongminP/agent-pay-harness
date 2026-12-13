import type { ChatNode, PurchaseCard } from "@/lib/model";
import { tonysLines } from "@/lib/fixtures";

export function PurchaseStack({ items, hidden }: { items: PurchaseCard[]; hidden: boolean }) {
  if (hidden) return null;
  return (
    <>
      <div className="pstack">
        {items.map((item) => (
          <PurchaseCardView key={item.id} item={item} />
        ))}
      </div>
      <div className="prow">
        {items.map((item) => (
          <PurchaseCardView key={item.id} item={item} />
        ))}
      </div>
    </>
  );
}

function PurchaseCardView({ item }: { item: PurchaseCard }) {
  const outline = item.outline === "bad" ? " bad" : item.outline === "blk" ? " blk" : "";
  return (
    <div className={`pk${outline}`}>
      <div className="pk1">
        <b>{item.title}</b>
        <span className="chip">{item.amount}</span>
      </div>
      <div className="pk2">
        <span className={`dot ${item.tone}`} />
        {item.status}
      </div>
    </div>
  );
}

export function CartCard({
  merchant,
  signed,
  lines,
  total,
  approve,
  onApprove,
}: {
  merchant: string;
  signed: boolean;
  lines: { label: string; amount: string }[];
  total: string;
  approve: boolean;
  onApprove?: () => void;
}) {
  return (
    <div className="cart">
      <div className="hd">
        {merchant}
        {signed ? <small>Signed</small> : null}
      </div>
      {lines.map((line) => (
        <div className="ln" key={line.label}>
          <span>{line.label}</span>
          <span>{line.amount}</span>
        </div>
      ))}
      <div className="ln tot">
        <span>Total</span>
        <span>{total}</span>
      </div>
      {approve ? (
        <div className="arow">
          <button className="approve" type="button" onClick={onApprove}>
            Approve
          </button>
        </div>
      ) : null}
    </div>
  );
}

export function ChatThread({ nodes, onApprove, notice }: { nodes: ChatNode[]; onApprove: () => void; notice: string | null }) {
  return (
    <div className="chat">
      {nodes.map((node, index) => {
        if (node.kind === "user") return <div className="user" key={index}>{node.text}</div>;
        if (node.kind === "bub") return <div className="bub" key={index}>{node.text}</div>;
        if (node.kind === "pill") {
          return (
            <div className={`pill ${node.tone === "plain" ? "" : node.tone}`} key={index}>
              {node.dot ? <span className={`dot ${node.dot}`} /> : null}
              {node.text}
            </div>
          );
        }
        if (node.kind === "cart") {
          return (
            <CartCard
              key={index}
              merchant={node.merchant}
              signed={node.signed}
              lines={node.lines}
              total={node.total}
              approve={node.approve}
              onApprove={onApprove}
            />
          );
        }
        return (
          <div className={`card ${node.tone}`} key={index}>
            <div className="t">
              <span>{node.title}</span>
              {node.tag ? <span className="tag">{node.tag}</span> : null}
            </div>
            {node.sub ? (
              <div className="pill amb sub">
                {node.sub.dot ? <span className={`dot ${node.sub.dot}`} /> : null}
                {node.sub.text}
              </div>
            ) : null}
          </div>
        );
      })}
      {notice ? (
        <div className="pill amb">
          <span className="dot a" />
          {notice}
        </div>
      ) : null}
    </div>
  );
}

export function LogCart() {
  return <CartCard merchant="Tony's Pizza" signed lines={tonysLines} total="$1.85" approve={false} />;
}
