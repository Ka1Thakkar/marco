import { useState } from "react";
import { cancelOrder, deliverOrder, payOrder, refundOrder, shipOrder } from "./api";

type Order = { id: string; status: string; total: number };

export function OrderPage({ order }: { order: Order }) {
  const [saving, setSaving] = useState<"idle" | "saving" | "failed">("idle");

  async function run(call: (id: string) => Promise<Response>) {
    setSaving("saving");
    const res = await call(order.id);
    setSaving(res.ok ? "idle" : "failed");
  }

  return (
    <section>
      <h1>Order {order.id}</h1>
      <p>Status: {order.status}</p>
      <button onClick={() => run(payOrder)}>Pay</button>
      <button onClick={() => run(shipOrder)}>Ship</button>
      <button onClick={() => run(deliverOrder)}>Mark delivered</button>
      <button onClick={() => run(cancelOrder)}>Cancel</button>
      <button onClick={() => run(refundOrder)}>Refund</button>
      {saving === "failed" && <p role="alert">That did not work. Try again.</p>}
    </section>
  );
}
