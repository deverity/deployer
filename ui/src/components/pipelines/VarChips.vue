<script setup lang="ts">
// Chips das variaveis DEPLOYER_*: o clique emite o texto ${VAR} para o pai inserir no cursor.
const DEPLOYER_VARS = ['DEPLOYER_PIPELINE', 'DEPLOYER_RUN_NUMBER', 'DEPLOYER_STATUS', 'DEPLOYER_FAILED_STEP', 'DEPLOYER_SUPPRESSED_STEPS', 'DEPLOYER_BRANCH', 'DEPLOYER_COMMIT', 'DEPLOYER_COMMIT_MESSAGE', 'DEPLOYER_TRIGGERED_BY', 'DEPLOYER_RUN_URL', 'DEPLOYER_TRIGGER', 'DEPLOYER_RUN_ID', 'DEPLOYER_PIPELINE_ID'];
const emit = defineEmits<{ insert: [text: string] }>();
</script>

<template>
  <div class="vars">
    <button v-for="v in DEPLOYER_VARS" :key="v" type="button" title="Inserir" @click="emit('insert', '${' + v + '}')">{{ '${' + v + '}' }}</button>
  </div>
</template>
