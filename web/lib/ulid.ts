const CROCKFORD = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/** 26-character Crockford id: 48-bit time, 80 bits of randomness. */
export function ulid(now = Date.now()): string {
  let time = "";
  let n = now;
  for (let i = 0; i < 10; i += 1) {
    time = CROCKFORD[n % 32] + time;
    n = Math.floor(n / 32);
  }
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  let rand = "";
  for (let i = 0; i < 16; i += 1) rand += CROCKFORD[bytes[i] % 32];
  return time + rand;
}
