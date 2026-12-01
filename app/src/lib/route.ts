import { useEffect, useState } from "react";

export type Route = "monitor" | "tune" | "bench" | "memory" | "ledger";
const ROUTES: Route[] = ["monitor", "tune", "bench", "memory", "ledger"];

export function parseRoute(hash: string): Route {
  const m = /^#\/?([a-z]+)/.exec(hash);
  const id = m?.[1] as Route | undefined;
  return id && ROUTES.includes(id) ? id : "monitor";
}

export function useRoute(): Route {
  const [route, setRoute] = useState<Route>(() => parseRoute(window.location.hash));
  useEffect(() => {
    const on = () => setRoute(parseRoute(window.location.hash));
    window.addEventListener("hashchange", on);
    return () => window.removeEventListener("hashchange", on);
  }, []);
  return route;
}
