/** Segredo aleatório em hex (16 bytes = 32 caracteres): token da API e webhooks. */
export function randomSecret(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('');
}
