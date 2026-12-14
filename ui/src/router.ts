// Rotas por hash (#/...): os links das notificacoes (DEPLOYER_RUN_URL = <url>/#/runs/<id>) continuam valendo.
import { createRouter, createWebHashHistory } from 'vue-router';
import HomeView from '@/views/HomeView.vue';
import ProjectView from '@/views/ProjectView.vue';
import VariablesView from '@/views/VariablesView.vue';
import MachineView from '@/views/MachineView.vue';
import UsersView from '@/views/UsersView.vue';
import IntegrationsView from '@/views/IntegrationsView.vue';
import PipelineView from '@/views/PipelineView.vue';
import RunView from '@/views/RunView.vue';

export const router = createRouter({
  history: createWebHashHistory(),
  routes: [
    { path: '/', name: 'home', component: HomeView },
    { path: '/projects/:id(\\d+)', name: 'project', component: ProjectView, props: r => ({ id: Number(r.params.id), tab: 'pipelines' }) },
    { path: '/projects/:id(\\d+)/activity', name: 'project-activity', component: ProjectView, props: r => ({ id: Number(r.params.id), tab: 'activity' }) },
    { path: '/admin/variables', name: 'variables', component: VariablesView },
    { path: '/admin/machine', name: 'machine', component: MachineView },
    { path: '/admin/users', name: 'users', component: UsersView },
    { path: '/admin/integrations', name: 'integrations', component: IntegrationsView },
    { path: '/pipelines/:id(\\d+)', name: 'pipeline', component: PipelineView, props: r => ({ id: Number(r.params.id), tab: 'actions' }) },
    { path: '/pipelines/:id(\\d+)/runs', name: 'pipeline-runs', component: PipelineView, props: r => ({ id: Number(r.params.id), tab: 'runs' }) },
    { path: '/runs/:id(\\d+)', name: 'run', component: RunView, props: r => ({ id: Number(r.params.id) }) },
    { path: '/:rest(.*)*', redirect: '/' },
  ],
  scrollBehavior: () => ({ top: 0 }),
});
