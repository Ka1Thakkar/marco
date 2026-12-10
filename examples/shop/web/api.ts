// The browser's calls to the order API. marco links each one to its route.

export async function placeOrder(total: number, email: string) {
  const res = await fetch("/api/orders", { method: "POST", body: JSON.stringify({ total, email }) });
  return res.json();
}

export async function payOrder(id: string) {
  return fetch(`/api/orders/${id}/pay`, { method: "POST" });
}

export async function shipOrder(id: string) {
  return fetch(`/api/orders/${id}/ship`, { method: "POST" });
}

export async function deliverOrder(id: string) {
  return fetch(`/api/orders/${id}/deliver`, { method: "POST" });
}

export async function cancelOrder(id: string) {
  return fetch(`/api/orders/${id}/cancel`, { method: "POST" });
}

export async function refundOrder(id: string) {
  return fetch(`/api/orders/${id}/refund`, { method: "POST" });
}
