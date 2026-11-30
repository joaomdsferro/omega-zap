import { useEffect, useState } from "react";
import type { NetworkPack, StickerLibrary, StickerNetwork, StickerShelf } from "../backend";

/** The library, kept up to date with the phone; null while it loads or where there is none. */
export function useLibrary(stickers: StickerShelf | undefined, onError: (e: unknown) => void) {
  const [library, setLibrary] = useState<StickerLibrary | null>(null);
  useEffect(() => {
    if (!stickers) return;
    let alive = true;
    const load = () =>
      stickers
        .library()
        .then((l) => alive && setLibrary(l))
        .catch(onError);
    load();
    const stop = stickers.subscribe(load);
    return () => {
      alive = false;
      stop();
    };
  }, [stickers, onError]);
  return library;
}

/** A library file's address once it comes near; null while it loads, "failed" when it can't. */
export function useShelfUrl(stickers: StickerShelf, id: string, wanted: boolean, blob = false) {
  const [url, setUrl] = useState<string | null>(null);
  useEffect(() => {
    if (!wanted) return;
    let alive = true;
    let objectUrl: string | null = null;
    stickers
      .fileUrl(id)
      .then(async (loaded) => {
        // WebKitGTK plays videos only from blob: URLs.
        if (!blob) return loaded;
        const response = await fetch(loaded);
        if (!response.ok) throw new Error(`media answered ${response.status}`);
        objectUrl = URL.createObjectURL(await response.blob());
        return objectUrl;
      })
      .then((loaded) => alive && setUrl(loaded))
      .catch(() => alive && setUrl("failed"));
    return () => {
      alive = false;
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [stickers, id, wanted, blob]);
  return url;
}

/** The library's packs as they stand on another network, by source; empty where there is none. */
export function useNetworkPacks(network: StickerNetwork | undefined, onError: (e: unknown) => void) {
  const [packs, setPacks] = useState<Map<string, NetworkPack>>(() => new Map());
  useEffect(() => {
    if (!network) return;
    let alive = true;
    const load = () =>
      network
        .packs()
        .then((list) => alive && setPacks(new Map(list.map((p) => [p.source, p]))))
        .catch(onError);
    load();
    const stop = network.subscribe(load);
    return () => {
      alive = false;
      stop();
    };
  }, [network, onError]);
  return packs;
}
