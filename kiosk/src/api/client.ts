import { useEffect, useMemo, useState } from "react";
import type { DeviceHistory, DeviceView, Endpoints } from "./types";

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

export interface Each<T> {
  data: Record<string, T>;
  /** Why an id's last read failed; its previous data, if any, stays in `data`. */
  errors: Record<string, string>;
}

/**
 * One GET per id (`url(id)`): once, again when `revision` changes (a stream reopen) and
 * every 60 s, so it never polls faster than `useApi`. `accept` rejects a body that is not
 * usable. A failed read keeps that id's last data, which the caller can show as stale
 * instead of letting it vanish.
 */
function useEach<T>(
  ids: readonly string[],
  url: (id: string) => string,
  revision: number,
  accept: (body: T | null) => body is T,
): Each<T> {
  const key = ids.join(" ");
  const [state, setState] = useState<Each<T>>({ data: {}, errors: {} });
  useEffect(() => {
    if (!key) return;
    const controller = new AbortController();
    requests.add(controller);
    const read = async (id: string) => {
      try {
        const response = await fetch(apiUrl(url(id)), { signal: controller.signal });
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        const body = (await response.json()) as T | null;
        if (!accept(body)) throw new Error("Unexpected response");
        if (controller.signal.aborted) return;
        setState(({ data, errors }) => {
          const rest = { ...errors };
          delete rest[id];
          return { data: { ...data, [id]: body }, errors: rest };
        });
      } catch (error) {
        if (controller.signal.aborted) return;
        const message = error instanceof Error ? error.message : "Request failed";
        setState(({ data, errors }) => ({ data, errors: { ...errors, [id]: message } }));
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
    // `url` and `accept` are module-level functions, so they never retrigger the reads.
  }, [key, revision, url, accept]);
  return state;
}

/**
 * `/v1/devices/{id}` for each id. Between reads the stream's `devices.sample` frames keep the
 * views current; the caller freshens a view whose read failed, so it reads as stale.
 */
export const useDeviceViews = (ids: readonly string[], revision = 0) =>
  useEach<DeviceView>(ids, deviceUrl, revision, isView);
const deviceUrl = (id: string) => `/v1/devices/${id}`;
const isView = (view: DeviceView | null): view is DeviceView => !!view?.device;

/** `/v1/devices/{id}/history?range=24h` for each id: the overview's CPU sparklines. */
export const useDayHistories = (ids: readonly string[], revision = 0) =>
  useEach<DeviceHistory>(ids, dayHistoryUrl, revision, isHistory);
const dayHistoryUrl = (id: string) => `/v1/devices/${id}/history?range=24h`;
const isHistory = (history: DeviceHistory | null): history is DeviceHistory =>
  Array.isArray(history?.points);
