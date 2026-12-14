<script setup lang="ts">
import { onMounted, ref } from 'vue';
import { api, ApiError } from '@/api/client';
import type { MemberAccessLevel, PipelinePermissions, PipelinePermissionsInput, PipelinePermissionUser } from '@/api/types';

const props = defineProps<{ pipelineId: number }>();

const visible = ref(true);
const loading = ref(true);
const loadMessage = ref('');
const memberAccess = ref<MemberAccessLevel>('run');
const users = ref<PipelinePermissionUser[]>([]);
let initialMemberAccess: MemberAccessLevel = 'run';
let initialLevels = new Map<number, MemberAccessLevel | null>();

const levelLabel = (level: MemberAccessLevel) => ({
  run: 'Executar',
  view: 'Só ver',
  none: 'Sem acesso',
}[level]);

async function loadPermissions() {
  try {
    const data = await api<PipelinePermissions>('GET', `/api/pipelines/${props.pipelineId}/permissions`);
    memberAccess.value = data.member_access;
    users.value = data.users.map(user => ({ ...user }));
    initialMemberAccess = data.member_access;
    initialLevels = new Map(data.users.map(user => [user.user_id, user.level]));
  } catch (error) {
    if (error instanceof ApiError && error.status === 404) visible.value = false;
    else loadMessage.value = error instanceof Error ? error.message : String(error);
    throw error;
  } finally {
    loading.value = false;
  }
}

const loadPromise = loadPermissions();
onMounted(() => { void loadPromise.catch(() => {}); });

function setLevel(user: PipelinePermissionUser, event: Event) {
  const value = (event.target as HTMLSelectElement).value;
  user.level = value ? value as MemberAccessLevel : null;
}

function changed() {
  return memberAccess.value !== initialMemberAccess
    || users.value.some(user => user.level !== initialLevels.get(user.user_id));
}

async function saveIfChanged(): Promise<boolean> {
  try {
    await loadPromise;
  } catch (error) {
    if (!visible.value) return false;
    throw error;
  }
  if (!visible.value || !changed()) return false;

  const sentUsers = users.value.flatMap((user, rowIndex) => user.level
    ? [{ user_id: user.user_id, level: user.level, rowIndex }]
    : []);
  const body: PipelinePermissionsInput = {
    member_access: memberAccess.value,
    overrides: sentUsers.map(({ user_id, level }) => ({ user_id, level })),
  };
  try {
    const saved = await api<PipelinePermissions>('PUT', `/api/pipelines/${props.pipelineId}/permissions`, body);
    memberAccess.value = saved.member_access;
    users.value = saved.users.map(user => ({ ...user }));
    initialMemberAccess = saved.member_access;
    initialLevels = new Map(saved.users.map(user => [user.user_id, user.level]));
    return true;
  } catch (error) {
    if (error instanceof ApiError && error.field) {
      const match = error.field.match(/^overrides\.(\d+)\.(?:level|user_id)$/);
      if (match) {
        const row = sentUsers[Number(match[1])];
        if (row) throw new ApiError(error.message, error.status, error.shown, `overrides.${row.rowIndex}.level`);
      }
    }
    throw error;
  }
}

defineExpose({ saveIfChanged });
</script>

<template>
  <section v-if="visible" class="permissions">
    <div v-if="loading" class="hint">Carregando permissões…</div>
    <p v-else-if="loadMessage" class="hint" role="alert">{{ loadMessage }}</p>
    <template v-else>
      <div class="fld" data-field="member_access">
        <label for="member-access">Membros do projeto</label>
        <select id="member-access" v-model="memberAccess">
          <option value="run">Executar</option>
          <option value="view">Só ver</option>
          <option value="none">Sem acesso</option>
        </select>
      </div>
      <div v-if="users.length" class="table-wrap">
        <table class="tbl">
          <thead><tr><th>Membro</th><th>Acesso</th></tr></thead>
          <tbody>
            <tr v-for="(user, index) in users" :key="user.user_id">
              <td><b>{{ user.name }}</b><div class="hint">@{{ user.username }}</div></td>
              <td :data-field="`overrides.${index}.level`">
                <select :value="user.level ?? ''" :aria-label="`Acesso de ${user.name}`" @change="setLevel(user, $event)">
                  <option value="">Padrão ({{ levelLabel(memberAccess) }})</option>
                  <option value="run">Executar</option>
                  <option value="view">Só ver</option>
                  <option value="none">Sem acesso</option>
                </select>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <p v-else class="hint">Nenhum membro no projeto — adicione membros no cadastro do projeto.</p>
      <p class="hint">Administradores sempre têm acesso total. Sem acesso: o pipeline some para a pessoa.</p>
    </template>
  </section>
</template>

<style scoped>
.permissions { display: flex; flex-direction: column; gap: 4px; }
.permissions .table-wrap { margin-top: 12px; }
.permissions .hint { margin: 4px 0; font-size: 12px; color: var(--muted); }
.permissions td select { width: 100%; }
</style>
