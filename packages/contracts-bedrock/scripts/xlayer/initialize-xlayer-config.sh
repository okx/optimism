#!/usr/bin/env bash
set -euo pipefail

# Required:
#   L2_RPC_URL
#   XLAYER_CONFIG_CHAIN_ID
#   XLAYER_CONFIG_INIT_EOA
#   XLAYER_CONFIG_INIT_PRIVATE_KEY
#   XLAYER_EOA_POLICY_ADDRESS
#
# Dry-run by default. Set BROADCAST=1 to send the initialization transaction.

: "${L2_RPC_URL:?set L2_RPC_URL}"
: "${XLAYER_CONFIG_CHAIN_ID:?set XLAYER_CONFIG_CHAIN_ID}"
: "${XLAYER_CONFIG_INIT_EOA:?set XLAYER_CONFIG_INIT_EOA}"
: "${XLAYER_CONFIG_INIT_PRIVATE_KEY:?set XLAYER_CONFIG_INIT_PRIVATE_KEY}"
: "${XLAYER_EOA_POLICY_ADDRESS:?set XLAYER_EOA_POLICY_ADDRESS}"

if ! command -v cast >/dev/null 2>&1; then
  echo "cast is required" >&2
  exit 1
fi

xlayer_config=0x786C617965720000000000000000000000000000

# global + Gasless + Blacklist + ML_DSA + SLH_DSA + EOA + 7702 + ecrecover
feature_word=255
policy_hex=${XLAYER_EOA_POLICY_ADDRESS#0x}
policy_value=0x000000000000000000000000${policy_hex}

actual_chain_id=$(cast chain-id --rpc-url "${L2_RPC_URL}")
if [[ "${actual_chain_id}" != "${XLAYER_CONFIG_CHAIN_ID}" ]]; then
  echo "unexpected chain id: ${actual_chain_id}" >&2
  exit 1
fi

signer=$(cast wallet address --private-key "${XLAYER_CONFIG_INIT_PRIVATE_KEY}")
signer_lc=$(printf '%s' "${signer}" | tr '[:upper:]' '[:lower:]')
expected_owner_lc=$(printf '%s' "${XLAYER_CONFIG_INIT_EOA}" | tr '[:upper:]' '[:lower:]')
if [[ "${signer_lc}" != "${expected_owner_lc}" ]]; then
  echo "private key does not match XLAYER_CONFIG_INIT_EOA" >&2
  exit 1
fi

calldata=$(cast calldata \
  "setConfig(uint256[],(uint256,bytes32[])[])" \
  "[${feature_word}]" \
  "[(5,[${policy_value}]),(6,[${policy_value}]),(7,[${policy_value}])]")

echo "XLayerConfig: ${xlayer_config}"
echo "Init EOA: ${XLAYER_CONFIG_INIT_EOA}"
echo "EOA policy: ${XLAYER_EOA_POLICY_ADDRESS}"
echo "Feature word: ${feature_word}"
echo "Calldata: ${calldata}"

if [[ "${BROADCAST:-0}" != "1" ]]; then
  echo "Dry run only. Set BROADCAST=1 to send."
  exit 0
fi

cast send "${xlayer_config}" \
  "setConfig(uint256[],(uint256,bytes32[])[])" \
  "[${feature_word}]" \
  "[(5,[${policy_value}]),(6,[${policy_value}]),(7,[${policy_value}])]" \
  --rpc-url "${L2_RPC_URL}" \
  --private-key "${XLAYER_CONFIG_INIT_PRIVATE_KEY}" \
  --confirmations 1

actual_owner=$(cast call "${xlayer_config}" "owner()(address)" --rpc-url "${L2_RPC_URL}")
actual_owner_lc=$(printf '%s' "${actual_owner}" | tr '[:upper:]' '[:lower:]')
if [[ "${actual_owner_lc}" != "${expected_owner_lc}" ]]; then
  echo "unexpected owner: ${actual_owner}" >&2
  exit 1
fi

expected_policy_lc=$(printf '%s' "${XLAYER_EOA_POLICY_ADDRESS}" | tr '[:upper:]' '[:lower:]')

for bit in 5 6 7; do
  actual_policy=$(cast call "${xlayer_config}" "getFeatureEnabled(uint256)(bool,bytes32[])" "${bit}" --rpc-url "${L2_RPC_URL}" | tail -n 1 | tr -d '[] ')
  actual_policy_lc=$(printf '%s' "${actual_policy}" | tr '[:upper:]' '[:lower:]')
  if [[ "${actual_policy_lc}" != "${expected_policy_lc}" ]]; then
    echo "unexpected EOA policy address for bit ${bit}: ${actual_policy}" >&2
    exit 1
  fi
done

cast call "${xlayer_config}" "getConfig()((uint256[],(uint256,bytes32[])[]))" --rpc-url "${L2_RPC_URL}"
echo "XLayerConfig initialization verified."
