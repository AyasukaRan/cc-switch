import { useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { authApi } from "@/lib/api";
import { CODEX_OAUTH_DUPLICATE_ACCOUNT_ERROR } from "@/lib/api/auth";
import { invalidateManagedAuthQuotaCaches } from "@/lib/query/subscription";
import { toast } from "@/lib/toast";

const errorKeys = new Map([
  ["codex_oauth_import_invalid_json", "jsonEditor.invalidJson"],
  ["codex_oauth_import_too_large", "codexOauth.importAuth.tooLarge"],
  ["codex_oauth_import_wrong_mode", "codexOauth.importAuth.wrongMode"],
  ["codex_oauth_import_missing_tokens", "codexOauth.importAuth.missingTokens"],
  [
    "codex_oauth_import_invalid_identity",
    "codexOauth.importAuth.invalidIdentity",
  ],
  [CODEX_OAUTH_DUPLICATE_ACCOUNT_ERROR, "codexOauth.duplicateAccount"],
]);

export function CodexAuthImportDialog({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const pasted = useRef<HTMLInputElement>(null);
  const picker = useRef<HTMLInputElement>(null);
  const [pending, setPending] = useState(false);
  const [errorKey, setErrorKey] = useState("");

  async function submit(file?: File) {
    if (pending) return;
    setErrorKey("");
    setPending(true);
    try {
      if (file && file.size > 1024 * 1024) {
        setErrorKey("codexOauth.importAuth.tooLarge");
        return;
      }
      const raw = file ? await file.text() : (pasted.current?.value ?? "");
      const account = await authApi.importCodexAccount(raw);
      if (pasted.current) pasted.current.value = "";
      await Promise.all([
        queryClient.invalidateQueries({
          queryKey: ["managed-auth-status", "codex_oauth"],
        }),
        invalidateManagedAuthQuotaCaches(queryClient, "codex_oauth", {
          accountId: account.id,
        }),
      ]);
      toast.success(t("authCenter.toast.added", { service: "ChatGPT" }));
      onClose();
    } catch (error) {
      const code = error instanceof Error ? error.message : String(error);
      setErrorKey(errorKeys.get(code) ?? "codexOauth.importAuth.failed");
    } finally {
      setPending(false);
    }
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !pending) onClose();
      }}
    >
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("codexOauth.importAuth.title")}</DialogTitle>
          <DialogDescription>
            {t("codexOauth.importAuth.hint")}
          </DialogDescription>
        </DialogHeader>
        <form
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <div className="space-y-3 px-6">
            <Button
              type="button"
              variant="neutral"
              disabled={pending}
              onClick={() => picker.current?.click()}
            >
              {t("codexOauth.importAuth.fromFile")}
            </Button>
            <input
              type="file"
              ref={picker}
              hidden
              accept=".json,application/json"
              aria-label={t("codexOauth.importAuth.fromFile")}
              onChange={(event) => {
                const file = event.target.files?.[0];
                event.target.value = "";
                if (file) void submit(file);
              }}
            />
            <Input
              ref={pasted}
              type="password"
              required
              autoComplete="off"
              disabled={pending}
              aria-label={t("codexOauth.importAuth.paste")}
              placeholder={t("codexOauth.importAuth.paste")}
            />
            {errorKey && (
              <p role="alert" className="text-sm text-danger-text">
                {t(errorKey)}
              </p>
            )}
          </div>
          <DialogFooter>
            <Button
              type="button"
              variant="neutral"
              disabled={pending}
              onClick={onClose}
            >
              {t("common.cancel")}
            </Button>
            <Button type="submit" disabled={pending}>
              {t("common.import")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
