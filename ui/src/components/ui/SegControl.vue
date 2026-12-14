<script setup lang="ts">
// Botoes segmentados (ex.: Membro | Administrador). Uso: <SegControl v-model="role" :options="[['member','Membro'],['admin','Administrador']]" />
defineProps<{ options: [string, string][] }>();
const model = defineModel<string>({ required: true });
</script>

<template>
  <div class="seg">
    <button v-for="[v, label] in options" :key="v" type="button" :class="{ sel: v === model }" @click="model = v">{{ label }}</button>
  </div>
</template>
