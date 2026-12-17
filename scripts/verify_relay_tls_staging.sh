#!/usr/bin/env bash
set -euo pipefail

MODE=""
HOST=""
TLS_PORT="45722"
PLAIN_PORT="45721"
METRICS_URL="http://127.0.0.1:9090"
CHECK_LOCAL_SOCKETS=0
OUT_DIR=""

usage() {
  cat <<'EOF'
Usage: verify_relay_tls_staging.sh --mode <dual|rollback> [options]

Automates non-secret Tetherly relay staging verification checks from
deploy/relay/README.md Sections 4.3 (dual-listener) and 4.4 (rollback).
This script never accepts, reads, or prints relay tokens or private keys.

Options:
  --mode <dual|rollback>     Verification mode (required)
  --host <hostname>          Staging relay hostname for TLS/rollback probe
  --tls-port <port>          TLS listener port (default: 45722)
  --plain-port <port>        Legacy plaintext listener port (default: 45721)
  --metrics-url <url>        Metrics HTTP base URL (default: http://127.0.0.1:9090)
  --check-local-sockets      Inspect local TCP listeners via ss -ltn
  --out-dir <dir>            Directory to save non-secret verification outputs
  -h, --help                 Show this help message and exit
EOF
}

die() {
  printf 'ERROR: %s\n' "$*" >&2
  exit 1
}

require_cmd() {
  command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

validate_port() {
  local name="$1"
  local value="$2"
  [[ "${value}" =~ ^[0-9]+$ ]] || die "${name} must be a numeric port: ${value}"
  if (( value < 1 || value > 65535 )); then
    die "${name} must be between 1 and 65535: ${value}"
  fi
}

parse_metrics_port() {
  local url="$1"
  local rest="${url#*://}"
  if [[ "${rest}" == "${url}" ]]; then
    die "--metrics-url must include http:// or https:// scheme: ${url}"
  fi
  local authority="${rest%%/*}"
  authority="${authority%%\?*}"
  authority="${authority%%#*}"
  if [[ "${authority}" =~ ^\[[^]]+\]:([0-9]+)$ ]]; then
    printf '%s\n' "${BASH_REMATCH[1]}"
  elif [[ "${authority}" =~ ^[^:]+:([0-9]+)$ ]]; then
    printf '%s\n' "${BASH_REMATCH[1]}"
  elif [[ "${url}" == https://* ]]; then
    printf '443\n'
  else
    printf '80\n'
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --mode)
      [[ $# -ge 2 ]] || die "--mode requires a value"
      MODE="$2"
      shift 2
      ;;
    --host)
      [[ $# -ge 2 ]] || die "--host requires a value"
      HOST="$2"
      shift 2
      ;;
    --tls-port)
      [[ $# -ge 2 ]] || die "--tls-port requires a value"
      TLS_PORT="$2"
      shift 2
      ;;
    --plain-port)
      [[ $# -ge 2 ]] || die "--plain-port requires a value"
      PLAIN_PORT="$2"
      shift 2
      ;;
    --metrics-url)
      [[ $# -ge 2 ]] || die "--metrics-url requires a value"
      METRICS_URL="$2"
      shift 2
      ;;
    --check-local-sockets)
      CHECK_LOCAL_SOCKETS=1
      shift
      ;;
    --out-dir)
      [[ $# -ge 2 ]] || die "--out-dir requires a value"
      OUT_DIR="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      usage >&2
      die "unknown argument: $1"
      ;;
  esac
done

case "${MODE}" in
  dual|rollback) ;;
  "")
    usage >&2
    die "--mode <dual|rollback> is required"
    ;;
  *)
    usage >&2
    die "invalid --mode '${MODE}'; expected 'dual' or 'rollback'"
    ;;
esac

validate_port "--tls-port" "${TLS_PORT}"
validate_port "--plain-port" "${PLAIN_PORT}"
if [[ "${TLS_PORT}" == "${PLAIN_PORT}" ]]; then
  die "--tls-port and --plain-port must differ (${TLS_PORT})"
fi

METRICS_PORT="$(parse_metrics_port "${METRICS_URL}")"
validate_port "--metrics-url port" "${METRICS_PORT}"

if [[ -n "${OUT_DIR}" ]]; then
  mkdir -p "${OUT_DIR}"
fi

require_cmd curl
METRICS_BASE="${METRICS_URL%/}"

printf '[1/3] Checking relay health and metrics at %s\n' "${METRICS_BASE}"
HEALTH_OUT="$(curl -fsS --connect-timeout 5 --max-time 15 "${METRICS_BASE}/health")"
HEALTH_OUT="${HEALTH_OUT%$'\r'}"
[[ "${HEALTH_OUT}" == "ok" ]] || die "${METRICS_BASE}/health returned '${HEALTH_OUT}', expected 'ok'"
METRICS_OUT="$(curl -fsS --connect-timeout 5 --max-time 15 "${METRICS_BASE}/metrics")"
[[ -n "${METRICS_OUT}" ]] || die "${METRICS_BASE}/metrics returned an empty response"

if [[ -n "${OUT_DIR}" ]]; then
  printf '%s\n' "${HEALTH_OUT}" > "${OUT_DIR}/health-${MODE}.txt"
  printf '%s\n' "${METRICS_OUT}" > "${OUT_DIR}/metrics-${MODE}.txt"
fi
printf 'PASS: /health and /metrics responded cleanly\n'

if [[ "${CHECK_LOCAL_SOCKETS}" -eq 1 ]]; then
  require_cmd ss
  require_cmd awk
  printf '[2/3] Checking local listening sockets via ss -ltn\n'
  SS_OUT="$(ss -ltn)"
  if [[ -n "${OUT_DIR}" ]]; then
    printf '%s\n' "${SS_OUT}" > "${OUT_DIR}/sockets-${MODE}.txt"
  fi

  awk -v mode="${MODE}" \
      -v plain_port="${PLAIN_PORT}" \
      -v tls_port="${TLS_PORT}" \
      -v metrics_port="${METRICS_PORT}" '
    $1 == "LISTEN" {
      local_ep = $4
      port = local_ep
      sub(/^.*:/, "", port)
      addr = local_ep
      sub(/:[^:]*$/, "", addr)
      gsub(/^\[|\]$/, "", addr)
      sub(/%.*$/, "", addr)

      if (port == plain_port) {
        plain_found = 1
      }
      if (port == tls_port) {
        tls_found = 1
      }
      if (port == metrics_port) {
        metrics_found = 1
        if (addr ~ /^127\./ || addr == "::1") {
          metrics_loopback = 1
        } else {
          metrics_non_loopback = 1
          non_loopback_addrs = non_loopback_addrs (non_loopback_addrs ? ", " : "") local_ep
        }
      }
    }
    END {
      if (!plain_found) {
        printf("FAIL: legacy plaintext port %s is not listening\n", plain_port) > "/dev/stderr"
        exit 1
      }
      if (!metrics_found) {
        printf("FAIL: metrics port %s is not listening\n", metrics_port) > "/dev/stderr"
        exit 1
      }
      if (metrics_non_loopback || !metrics_loopback) {
        printf("FAIL: metrics port %s must bind to loopback only (found: %s)\n", metrics_port, non_loopback_addrs) > "/dev/stderr"
        exit 1
      }
      if (mode == "dual" && !tls_found) {
        printf("FAIL: TLS port %s is not listening in dual mode\n", tls_port) > "/dev/stderr"
        exit 1
      }
      if (mode == "rollback" && tls_found) {
        printf("FAIL: TLS port %s is still listening in rollback mode\n", tls_port) > "/dev/stderr"
        exit 1
      }
    }
  ' <<< "${SS_OUT}"

  if [[ "${MODE}" == "dual" ]]; then
    printf 'PASS: local sockets verified (plain:%s, tls:%s, metrics:%s loopback-only)\n' \
      "${PLAIN_PORT}" "${TLS_PORT}" "${METRICS_PORT}"
  else
    printf 'PASS: local sockets verified (plain:%s active, tls:%s closed, metrics:%s loopback-only)\n' \
      "${PLAIN_PORT}" "${TLS_PORT}" "${METRICS_PORT}"
  fi
else
  printf '[2/3] Skipping local socket check (--check-local-sockets not set)\n'
fi

is_ipv4_literal() {
  [[ "$1" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]]
}

is_ipv6_literal() {
  local h="${1#[}"
  h="${h%]}"
  [[ "${h}" == *:* && "${h}" =~ ^[0-9A-Fa-f:]+$ ]]
}

if [[ -n "${HOST}" ]]; then
  require_cmd openssl
  RAW_HOST="${HOST#[}"
  RAW_HOST="${RAW_HOST%]}"
  CONNECT_HOST="${RAW_HOST}"
  OPENSSL_HOST_ARGS=(-servername "${HOST}" -verify_hostname "${HOST}")
  OPENSSL_ROLLBACK_ARGS=(-servername "${HOST}")
  if is_ipv4_literal "${RAW_HOST}"; then
    OPENSSL_HOST_ARGS=(-verify_ip "${RAW_HOST}")
    OPENSSL_ROLLBACK_ARGS=()
  elif is_ipv6_literal "${RAW_HOST}"; then
    CONNECT_HOST="[${RAW_HOST}]"
    OPENSSL_HOST_ARGS=(-verify_ip "${RAW_HOST}")
    OPENSSL_ROLLBACK_ARGS=()
  fi

  if [[ "${MODE}" == "dual" ]]; then
    printf '[3/3] Probing TLS 1.3 handshake and certificate verification for %s:%s\n' \
      "${CONNECT_HOST}" "${TLS_PORT}"
    set +e
    if command -v timeout >/dev/null 2>&1; then
      OPENSSL_OUT="$(timeout 10 openssl s_client -connect "${CONNECT_HOST}:${TLS_PORT}" \
        "${OPENSSL_HOST_ARGS[@]}" \
        -tls1_3 -verify_return_error </dev/null 2>&1)"
    else
      OPENSSL_OUT="$(openssl s_client -connect "${CONNECT_HOST}:${TLS_PORT}" \
        "${OPENSSL_HOST_ARGS[@]}" \
        -tls1_3 -verify_return_error </dev/null 2>&1)"
    fi
    OPENSSL_RC=$?
    set -e

    if [[ -n "${OUT_DIR}" ]]; then
      printf '%s\n' "${OPENSSL_OUT}" > "${OUT_DIR}/tls-handshake.txt"
    fi

    if [[ "${OPENSSL_RC}" -ne 0 ]]; then
      printf '%s\n' "${OPENSSL_OUT}" >&2
      die "openssl s_client verification failed for ${HOST}:${TLS_PORT} (exit ${OPENSSL_RC})"
    fi
    if ! grep -q 'TLSv1\.3' <<< "${OPENSSL_OUT}"; then
      printf '%s\n' "${OPENSSL_OUT}" >&2
      die "TLSv1.3 session was not negotiated with ${HOST}:${TLS_PORT}"
    fi
    if ! grep -q 'Verify return code: 0 (ok)' <<< "${OPENSSL_OUT}"; then
      printf '%s\n' "${OPENSSL_OUT}" >&2
      die "OpenSSL certificate verification did not return 'Verify return code: 0 (ok)'"
    fi

    printf 'PASS: TLS 1.3 handshake and hostname/certificate check succeeded for %s:%s\n' \
      "${HOST}" "${TLS_PORT}"
    printf 'WARNING: OpenSSL uses its own trust store; this check does NOT replace stock Desktop/Android Mozilla-roots verification.\n'
  else
    printf '[3/3] Verifying TLS port %s:%s rejects connections after rollback\n' \
      "${CONNECT_HOST}" "${TLS_PORT}"
    set +e
    if command -v timeout >/dev/null 2>&1; then
      PROBE_OUT="$(timeout 5 openssl s_client -connect "${CONNECT_HOST}:${TLS_PORT}" \
        "${OPENSSL_ROLLBACK_ARGS[@]}" -tls1_3 </dev/null 2>&1)"
    else
      PROBE_OUT="$(openssl s_client -connect "${CONNECT_HOST}:${TLS_PORT}" \
        "${OPENSSL_ROLLBACK_ARGS[@]}" -tls1_3 </dev/null 2>&1)"
    fi
    PROBE_RC=$?
    set -e

    if [[ -n "${OUT_DIR}" ]]; then
      printf '%s\n' "${PROBE_OUT}" > "${OUT_DIR}/rollback-tls-probe.txt"
    fi

    if [[ "${PROBE_RC}" -eq 124 ]]; then
      printf '%s\n' "${PROBE_OUT}" >&2
      die "${CONNECT_HOST}:${TLS_PORT} TLS rollback probe timed out (rc=124); cannot verify closed port"
    fi
    if grep -qiE 'name or service not known|temporary failure in name resolution|nodename nor servname|getaddrinfo|could not resolve|bio_lookup_ex' <<< "${PROBE_OUT}"; then
      printf '%s\n' "${PROBE_OUT}" >&2
      die "${CONNECT_HOST}:${TLS_PORT} DNS resolution failed during rollback probe"
    fi
    if [[ "${PROBE_RC}" -eq 0 ]] || grep -q 'CONNECTED(' <<< "${PROBE_OUT}"; then
      printf '%s\n' "${PROBE_OUT}" >&2
      die "${CONNECT_HOST}:${TLS_PORT} still accepted a TLS/TCP connection after rollback"
    fi

    printf 'PASS: %s:%s failed/closed TLS dial cleanly after rollback\n' \
      "${CONNECT_HOST}" "${TLS_PORT}"
  fi
else
  printf '[3/3] Skipping remote TLS probe (--host not set)\n'
fi
