const MINUS = "−";

export function formatCents(cents: number): string {
  const sign = cents < 0 ? MINUS : "";
  const abs = Math.abs(cents);
  const dollars = Math.floor(abs / 100);
  const rem = (abs % 100).toString().padStart(2, "0");
  return `${sign}$${dollars.toLocaleString("en-US")}.${rem}`;
}

export function formatRuns(n: number): string {
  return n.toLocaleString("en-US");
}
