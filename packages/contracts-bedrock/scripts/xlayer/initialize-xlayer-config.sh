#!/usr/bin/env bash
set -euo pipefail

# Sends the first X Layer feature configuration through the L1 XLayerSystemConfig. Every
# setFeatureConfig call aggregates the complete config and forwards it to the L2 XLayerConfig
# precompile as a force tx, so each call needs a larger L2 effective block than the previous one.
#
# Required:
#   L1_RPC_URL
#   L2_RPC_URL
#   XLAYER_CONFIG_CHAIN_ID          expected L2 chain ID
#   XLAYER_SYSTEM_CONFIG_ADDRESS    L1 XLayerSystemConfig proxy
#   XLAYER_CONFIG_OWNER             XLayerSystemConfig owner
#   XLAYER_CONFIG_OWNER_PRIVATE_KEY key of XLAYER_CONFIG_OWNER
#   XLAYER_EOA_POLICY_ADDRESS       L2 EoaPolicy used by features 5, 6 and 7
#   XLAYER_L2_EFFECTIVE_BLOCK       L2 block of the first call; call i uses this value + i
#
# Optional:
#   XLAYER_FEATURE_IDS              space-separated feature IDs (default: "0 3 4 5 6 7")
#
# Dry-run by default. Set BROADCAST=1 to send the L1 transactions.

: "${L1_RPC_URL:?set L1_RPC_URL}"
: "${L2_RPC_URL:?set L2_RPC_URL}"
: "${XLAYER_CONFIG_CHAIN_ID:?set XLAYER_CONFIG_CHAIN_ID}"
: "${XLAYER_SYSTEM_CONFIG_ADDRESS:?set XLAYER_SYSTEM_CONFIG_ADDRESS}"
: "${XLAYER_CONFIG_OWNER:?set XLAYER_CONFIG_OWNER}"
: "${XLAYER_CONFIG_OWNER_PRIVATE_KEY:?set XLAYER_CONFIG_OWNER_PRIVATE_KEY}"
: "${XLAYER_EOA_POLICY_ADDRESS:?set XLAYER_EOA_POLICY_ADDRESS}"
: "${XLAYER_L2_EFFECTIVE_BLOCK:?set XLAYER_L2_EFFECTIVE_BLOCK}"

if ! command -v cast >/dev/null 2>&1; then
  echo "cast is required" >&2
  exit 1
fi

xlayer_config=0x786C617965720000000000000000000000000000
feature_ids=${XLAYER_FEATURE_IDS:-"0 3 4 5 6 7"}
policy_hex=${XLAYER_EOA_POLICY_ADDRESS#0x}
policy_value=0x000000000000000000000000${policy_hex}
lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }

actual_chain_id=$(cast chain-id --rpc-url "${L2_RPC_URL}")
if [[ "${actual_chain_id}" != "${XLAYER_CONFIG_CHAIN_ID}" ]]; then
  echo "unexpected L2 chain id: ${actual_chain_id}" >&2
  exit 1
fi

signer=$(cast wallet address --private-key "${XLAYER_CONFIG_OWNER_PRIVATE_KEY}")
if [[ "$(lower "${signer}")" != "$(lower "${XLAYER_CONFIG_OWNER}")" ]]; then
  echo "private key does not match XLAYER_CONFIG_OWNER" >&2
  exit 1
fi
owner=$(cast call "${XLAYER_SYSTEM_CONFIG_ADDRESS}" "owner()(address)" --rpc-url "${L1_RPC_URL}")
if [[ "$(lower "${owner}")" != "$(lower "${XLAYER_CONFIG_OWNER}")" ]]; then
  echo "XLayerSystemConfig owner is ${owner}" >&2
  exit 1
fi

# The precompile only accepts the L1-to-L2 alias of this chain's XLayerSystemConfig.
expected_alias=$(cast call "${xlayer_config}" "authorizedCaller()(address)" --rpc-url "${L2_RPC_URL}")
echo "XLayerSystemConfig: ${XLAYER_SYSTEM_CONFIG_ADDRESS}"
echo "L2 authorized caller: ${expected_alias}"
if [[ "$(lower "${expected_alias}")" == "0x0000000000000000000000000000000000000000" ]]; then
  echo "the L2 precompile has no XLayerSystemConfig configured for this chain" >&2
  exit 1
fi

effective_block=${XLAYER_L2_EFFECTIVE_BLOCK}
for id in ${feature_ids}; do
  case "${id}" in
    5 | 6 | 7) values="[${policy_value}]" ;;
    *) values="[]" ;;
  esac
  echo "setFeatureConfig(${id}, true, ${effective_block}, ${values})"
  if [[ "${BROADCAST:-0}" == "1" ]]; then
    cast send "${XLAYER_SYSTEM_CONFIG_ADDRESS}" \
      "setFeatureConfig(uint256,bool,uint256,bytes32[])" \
      "${id}" true "${effective_block}" "${values}" \
      --rpc-url "${L1_RPC_URL}" \
      --private-key "${XLAYER_CONFIG_OWNER_PRIVATE_KEY}" \
      --confirmations 1
  fi
  effective_block=$((effective_block + 1))
done

if [[ "${BROADCAST:-0}" != "1" ]]; then
  echo "Dry run only. Set BROADCAST=1 to send."
  exit 0
fi

echo "Latest L1 config:"
cast call "${XLAYER_SYSTEM_CONFIG_ADDRESS}" \
  "getLatestConfig()(uint256,(uint256,bytes32[])[],uint256)" --rpc-url "${L1_RPC_URL}"
echo "L2 pending config (empty once effective or before the deposits are derived):"
cast call "${xlayer_config}" \
  "getPendingConfig()(uint256,(uint256,bytes32[])[],uint256)" --rpc-url "${L2_RPC_URL}"
echo "L2 current config:"
cast call "${xlayer_config}" \
  "getConfig()(uint256,(uint256,bytes32[])[],uint256)" --rpc-url "${L2_RPC_URL}"
