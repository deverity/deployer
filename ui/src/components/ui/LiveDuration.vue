<script setup lang="ts">
import { computed } from 'vue';
import type { Status } from '@/api/types';
import { durOf, fmtDur } from '@/lib/format';
import { useNow } from '@/composables/useNow';
// Duracao que conta ao vivo enquanto status = running.
const props = defineProps<{ startedAt: string | null; finishedAt: string | null; status: Status }>();
const now = useNow();
const text = computed(() => fmtDur(durOf(props.startedAt, props.finishedAt, props.status, now.value)));
</script>

<template>
  <span>{{ startedAt ? text : '—' }}</span>
</template>
