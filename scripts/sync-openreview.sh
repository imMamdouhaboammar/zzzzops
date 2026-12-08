#!/usr/bin/env bash
set -euo pipefail

UPSTREAM_REPO="https://github.com/imMamdouhaboammar/openreview.git"
STATE_DIR="${HOME}/.config/zzzzops"
STATE_FILE="${STATE_DIR}/openreview-upstream.sha"
MODE="${1:---check}"

mkdir -p "${STATE_DIR}"

UPSTREAM_SHA="$(git ls-remote "${UPSTREAM_REPO}" HEAD | awk '{print $1}')"
if [[ -z "${UPSTREAM_SHA}" ]]; then
  echo '{"ok":false,"error":"failed to resolve upstream HEAD from imMamdouhaboammar/openreview"}' >&2
  exit 2
fi

LOCAL_SHA=""
if [[ -f "${STATE_FILE}" ]]; then
  LOCAL_SHA="$(tr -d '[:space:]' < "${STATE_FILE}")"
fi

INSTALLED_VERSION="missing"
if command -v openreview >/dev/null 2>&1; then
  INSTALLED_VERSION="$(openreview --version 2>/dev/null || echo 'installed')"
fi

UP_TO_DATE="false"
if [[ -n "${LOCAL_SHA}" && "${LOCAL_SHA}" == "${UPSTREAM_SHA}" ]]; then
  UP_TO_DATE="true"
fi

if [[ "${MODE}" == "--apply" ]]; then
  if [[ "${UP_TO_DATE}" == "true" ]]; then
    printf '{"ok":true,"action":"none","up_to_date":true,"upstream_sha":"%s","local_sha":"%s","installed_version":"%s"}\n' \
      "${UPSTREAM_SHA}" "${LOCAL_SHA}" "${INSTALLED_VERSION}"
    exit 0
  fi

  cargo install --git "${UPSTREAM_REPO}" --force
  printf '%s\n' "${UPSTREAM_SHA}" > "${STATE_FILE}"
  NEW_VERSION="$(openreview --version 2>/dev/null || echo 'installed')"
  printf '{"ok":true,"action":"updated","up_to_date":true,"upstream_sha":"%s","previous_sha":"%s","installed_version":"%s"}\n' \
    "${UPSTREAM_SHA}" "${LOCAL_SHA}" "${NEW_VERSION}"
  exit 0
fi

printf '{"ok":true,"repo":"imMamdouhaboammar/openreview","up_to_date":%s,"upstream_sha":"%s","local_sha":"%s","installed_version":"%s"}\n' \
  "${UP_TO_DATE}" "${UPSTREAM_SHA}" "${LOCAL_SHA}" "${INSTALLED_VERSION}"

if [[ "${UP_TO_DATE}" != "true" ]]; then
  exit 10
fi
