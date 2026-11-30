import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { isTauri } from "../lib/platform";

export const DEVICE_NAME_PREFIX = "Omega Zap";

/** What the phone lists this computer as, given the part people choose. */
export function deviceName(label: string) {
  return label ? `${DEVICE_NAME_PREFIX} - ${label}` : DEVICE_NAME_PREFIX;
}

/** The chosen part of the device name, the computer's name until changed. */
export function useDeviceLabel() {
  const [label, setLabel] = useState<string | null>(isTauri ? null : "");

  useEffect(() => {
    if (!isTauri) return;
    invoke<string>("device_label").then(setLabel).catch(console.error);
  }, []);

  const save = useCallback(async (next: string) => {
    if (!isTauri) return setLabel(next.trim());
    setLabel(await invoke<string>("set_device_label", { label: next }));
  }, []);

  return [label, save] as const;
}
