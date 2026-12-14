<script setup lang="ts">
import type { TriggerMode } from '@/api/types';
import AppIcon from './AppIcon.vue';
defineProps<{ trigger: TriggerMode }>();
</script>

<template>
  <span v-if="trigger === 'on_push'" class="chip accent"><AppIcon name="zap" />Ao fazer push</span>
  <span v-else class="chip"><AppIcon name="hand" />Manual</span>
</template>
