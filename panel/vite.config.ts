import react from '@vitejs/plugin-react';
import { defineConfig } from 'vitest/config';

const API_TARGET = 'http://127.0.0.1:8081';

/** Browser navigations (Accept: text/html) stay in the SPA; API calls proxy. */
function bypassForHtmlNavigation(req: {
  headers: { accept?: string | undefined };
}): string | undefined {
  const accept = req.headers.accept ?? '';
  return accept.includes('text/html') ? '/index.html' : undefined;
}

export default defineConfig({
  plugins: [react()],
  server: {
    proxy: {
      '/auth': { target: API_TARGET, bypass: bypassForHtmlNavigation },
      '/providers': { target: API_TARGET, bypass: bypassForHtmlNavigation },
      '/keys': { target: API_TARGET, bypass: bypassForHtmlNavigation },
      '/routes': { target: API_TARGET, bypass: bypassForHtmlNavigation },
      '/modes': { target: API_TARGET, bypass: bypassForHtmlNavigation },
      '/budgets': { target: API_TARGET, bypass: bypassForHtmlNavigation },
      '/feedback': { target: API_TARGET, bypass: bypassForHtmlNavigation },
      '/health': { target: API_TARGET, bypass: bypassForHtmlNavigation },
      '/calls': { target: API_TARGET, bypass: bypassForHtmlNavigation },
      '/live': { target: API_TARGET, ws: true, bypass: bypassForHtmlNavigation },
    },
  },
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/test/setup.ts'],
    css: false,
  },
});
