import { useEffect, useMemo, useState } from "react";
import type { DeviceView, Endpoints } from "./types";

export const apiUrl = (path: string) =>
  `${(import.meta.env.VITE_API_BASE ?? "").replace(/\/$/, "")}${path}`;
export interface Resource<T> {
  data: T | null;
  error: string | null;
  loading: boolean;
}

const requests = new Set<AbortController>();
export function abortApiRequests() {
  for (const controller of requests) controller.abort();
}

/**
 * `enabled: false` skips the request (for a resource the current page does not show).
 * `keepPrevious` keeps the last page on screen, marked `refreshing`, while a new query loads,
 * so paging a list dims it instead of collapsing it to a skeleton.
 */
export function useApi<K extends keyof Endpoints>(
  path: K,
  query = "",
  revision = 0,
  { enabled = true, keepPrevious = false }: { enabled?: boolean; keepPrevious?: boolean } = {},
): Resource<Endpoints[K]> & { refreshing: boolean } {
  const scope = `${path}${query}`;
  const [resource, setResource] = useState<
    Resource<Endpoints[K]> & { scope: string; revision: number }
  >({
    scope,
    revision,
    data: null,
    error: null,
    loading: true,
  });
  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    requests.add(controller);
    async function refresh() {
      try {
        const response = await fetch(apiUrl(path + query), { signal: controller.signal });
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        const data = (await response.json()) as Endpoints[K];
        if (!controller.signal.aborted)
          setResource({ scope, revision, data, error: null, loading: false });
      } catch (error) {
        if (!controller.signal.aborted)
          setResource({
            scope,
            revision,
            data: null,
            error: error instanceof Error ? error.message : "Request failed",
            loading: false,
          });
      }
    }
    void refresh();
    const timer = setInterval(() => {
      void refresh();
    }, 60_000);
    return () => {
      controller.abort();
      requests.delete(controller);
      clearInterval(timer);
    };
  }, [path, query, scope, revision, enabled]);
  // A revision bump refetches the same resource: the last response (or error) stays on
  // screen, marked `refreshing`, until the new one lands, so a stream-driven refresh never
  // flashes a skeleton, collapses a card or remounts its chart. A new path or query starts
  // from loading.
  const current = resource.scope === scope;
  const refreshing = current && resource.revision !== revision;
  return useMemo(
    () =>
      !enabled
        ? { data: null, error: null, loading: false, refreshing: false }
        : current
          ? { data: resource.data, error: resource.error, loading: resource.loading, refreshing }
          : keepPrevious && resource.data !== null
            ? { data: resource.data, error: null, loading: false, refreshing: true }
            : { data: null, error: null, loading: true, refreshing: false },
    [enabled, current, keepPrevious, resource, refreshing],
  );
}

export interface DeviceViews {
  views: Record<string, DeviceView>;
  /** Why a device's last read failed; its previous view, if any, stays in `views`. */
  errors: Record<string, string>;
}

/**
 * `/v1/devices/{id}` for each id: once, again when `revision` changes (a stream reopen)
 * and every 60 s. Between reads the stream's `devices.sample` frames keep the views
 * current, so this never polls faster than `useApi`. A failed read keeps that device's
 * last view, which the caller freshens, so it reads as stale instead of vanishing.
 */
export function useDeviceViews(ids: readonly string[], revision = 0): DeviceViews {
  const key = ids.join(" ");
  const [state, setState] = useState<DeviceViews>({ views: {}, errors: {} });
  useEffect(() => {
    if (!key) return;
    const controller = new AbortController();
    requests.add(controller);
    const read = async (id: string) => {
      try {
        const response = await fetch(apiUrl(`/v1/devices/${id}`), { signal: controller.signal });
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        const view = (await response.json()) as DeviceView | null;
        if (!view?.device) throw new Error("No device view");
        if (controller.signal.aborted) return;
        setState(({ views, errors }) => {
          const rest = { ...errors };
          delete rest[id];
          return { views: { ...views, [id]: view }, errors: rest };
        });
      } catch (error) {
        if (controller.signal.aborted) return;
        const message = error instanceof Error ? error.message : "Request failed";
        setState(({ views, errors }) => ({ views, errors: { ...errors, [id]: message } }));
      }
    };
    const refresh = () => {
      for (const id of key.split(" ")) void read(id);
    };
    refresh();
    const timer = setInterval(refresh, 60_000);
    return () => {
      controller.abort();
      requests.delete(controller);
      clearInterval(timer);
    };
  }, [key, revision]);
  return state;
}
