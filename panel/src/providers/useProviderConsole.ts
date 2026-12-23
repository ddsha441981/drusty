import { useCallback, useEffect, useState } from 'react';
import type {
  ApiResult,
  MaskedKey,
  ProviderInput,
  ProviderUpdate,
  ProviderView,
} from '../providersApi';
import {
  addProvider,
  disableProvider,
  listKeyHealth,
  listProviders,
  listRoutes,
  reorderRoutes,
  rotateProviderKey,
  updateProvider,
} from '../providersApi';
import type { KeyHealthEntry, RouteRow } from '../providersApi';

type Loaded =
  | { ok: true; providers: ProviderView[]; health: KeyHealthEntry[]; routes: RouteRow[] }
  | { ok: false; message: string };

async function loadAll(): Promise<Loaded> {
  const [providerResult, healthResult, routeResult] = await Promise.all([
    listProviders(),
    listKeyHealth(),
    listRoutes(),
  ]);
  if (!providerResult.ok) return { ok: false, message: providerResult.message };
  if (!healthResult.ok) return { ok: false, message: healthResult.message };
  if (!routeResult.ok) return { ok: false, message: routeResult.message };
  return {
    ok: true,
    providers: providerResult.data,
    health: healthResult.data,
    routes: routeResult.data,
  };
}

export interface ProviderConsoleState {
  providers: ProviderView[] | null;
  health: KeyHealthEntry[];
  routes: RouteRow[];
  error: string | null;
  notice: string | null;
  onAdd: (input: ProviderInput) => Promise<ApiResult<ProviderView>>;
  onUpdate: (provider: ProviderView, update: ProviderUpdate) => Promise<ApiResult<ProviderView>>;
  onToggleEnabled: (provider: ProviderView) => Promise<ApiResult<ProviderView>>;
  onRotate: (
    provider: ProviderView,
    secret: string,
    label: string,
  ) => Promise<ApiResult<MaskedKey>>;
  onReorder: (task: string, routeIds: string[]) => Promise<void>;
}

export function useProviderConsole(): ProviderConsoleState {
  const [providers, setProviders] = useState<ProviderView[] | null>(null);
  const [health, setHealth] = useState<KeyHealthEntry[]>([]);
  const [routes, setRoutes] = useState<RouteRow[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const apply = useCallback((loaded: Loaded): void => {
    if (!loaded.ok) {
      setError(loaded.message);
      return;
    }
    setError(null);
    setProviders(loaded.providers);
    setHealth(loaded.health);
    setRoutes(loaded.routes);
  }, []);

  const refresh = useCallback(async (): Promise<void> => {
    apply(await loadAll());
  }, [apply]);

  useEffect(() => {
    let active = true;
    void loadAll().then((loaded) => {
      if (active) apply(loaded);
    });
    return () => {
      active = false;
    };
  }, [apply]);

  const onAdd = useCallback(
    async (input: ProviderInput): Promise<ApiResult<ProviderView>> => {
      const result = await addProvider(input);
      if (result.ok) {
        await refresh();
        setNotice(`Added provider ${result.data.name}.`);
      }
      return result;
    },
    [refresh],
  );

  const onUpdate = useCallback(
    async (provider: ProviderView, update: ProviderUpdate): Promise<ApiResult<ProviderView>> => {
      const result = await updateProvider(provider.id, update);
      if (result.ok) {
        await refresh();
        setNotice(`Updated provider ${result.data.name}.`);
      }
      return result;
    },
    [refresh],
  );

  const onToggleEnabled = useCallback(
    async (provider: ProviderView): Promise<ApiResult<ProviderView>> => {
      if (provider.enabled) {
        const result = await disableProvider(provider.id);
        if (result.ok) {
          await refresh();
          setNotice(`Disabled provider ${provider.name}.`);
        }
        return result;
      }
      return onUpdate(provider, { enabled: true });
    },
    [onUpdate, refresh],
  );

  const onRotate = useCallback(
    async (
      provider: ProviderView,
      secret: string,
      label: string,
    ): Promise<ApiResult<MaskedKey>> => {
      const result = await rotateProviderKey(provider.id, secret, label);
      if (result.ok) {
        await refresh();
        setNotice(`Rotated key for ${provider.name}: ${result.data.masked}.`);
      }
      return result;
    },
    [refresh],
  );

  const onReorder = useCallback(async (task: string, routeIds: string[]): Promise<void> => {
    const result = await reorderRoutes(task, routeIds);
    if (result.ok) {
      setRoutes(result.data);
      setError(null);
      setNotice(`Saved ${task} priority order.`);
    } else {
      setError(result.message);
    }
  }, []);

  return {
    providers,
    health,
    routes,
    error,
    notice,
    onAdd,
    onUpdate,
    onToggleEnabled,
    onRotate,
    onReorder,
  };
}
