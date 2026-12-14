<script setup lang="ts">
import { computed } from 'vue';
import { fmtDate, relTime } from '@/lib/format';
import { useNow } from '@/composables/useNow';
// "ha 5 min" que se atualiza sozinho; a data completa fica no title.
const props = defineProps<{ at: string | null | undefined }>();
const now = useNow();
const text = computed(() => relTime(props.at, now.value));
</script>

<template>
  <span :title="fmtDate(at)">{{ text }}</span>
</template>
