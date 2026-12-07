import type { Api } from "./api/client";

export const MAX_INLINE_TRANSFER_BYTES = 16 * 1024 * 1024;
export const MAX_INLINE_TRANSFER_MB = 16;

/** Encode binary data into a standard Base64 string without overflowing call-stack arguments. */
export function encodeBytesToBase64(input: ArrayBuffer | Uint8Array): string {
  const arr = input instanceof Uint8Array ? input : new Uint8Array(input);
  let bin = "";
  for (let i = 0; i < arr.length; i += 8192) {
    bin += String.fromCharCode(...arr.subarray(i, i + 8192));
  }
  return btoa(bin);
}

export type InlineUploadResult = {
  sent: string[];
  oversized: File[];
  failed: Array<{ file: File; error: string }>;
};

/**
 * Upload browser-selected or dropped `File` objects via `/api/v1/transfers/client`,
 * enforcing the 16 MiB inline guard BEFORE calling `file.arrayBuffer()` so large
 * files never cause renderer OOMs, and isolating per-file errors for partial success.
 */
export async function uploadInlineClientFiles(
  api: Pick<Api, "sendClientFile">,
  files: File[],
  peer?: string,
): Promise<InlineUploadResult> {
  const sent: string[] = [];
  const oversized: File[] = [];
  const failed: Array<{ file: File; error: string }> = [];

  for (const file of files) {
    if (file.size > MAX_INLINE_TRANSFER_BYTES) {
      oversized.push(file);
      continue;
    }
    try {
      const buf = await file.arrayBuffer();
      await api.sendClientFile({
        ...(peer ? { peer } : {}),
        name: file.name,
        data_base64: encodeBytesToBase64(buf),
      });
      sent.push(file.name);
    } catch (err) {
      failed.push({
        file,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }

  return { sent, oversized, failed };
}
