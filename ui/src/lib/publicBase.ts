import { api } from '@/api/client';
import type { SetupConfig } from '@/api/types';

/** Endereço que a equipe acessa: a URL pública do servidor ou, sem ela, o desta aba (sem barra no fim). */
export async function publicBase(): Promise<string> {
  try {
    const config = await api<SetupConfig>('GET', '/api/setup/config');
    const value = config.effective.public_url.value;
    if (value) return value.replace(/\/+$/, '');
  } catch { /* sem permissão ou servidor antigo */ }
  return window.location.origin;
}
