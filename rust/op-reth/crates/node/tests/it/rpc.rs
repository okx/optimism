//! RPC integration tests.

use reth_chainspec::EthChainSpec;
use reth_network::types::NatResolver;
use reth_node_builder::{NodeBuilder, NodeHandle};
use reth_node_core::{
    args::{NetworkArgs, RpcServerArgs},
    node_config::NodeConfig,
};
use reth_optimism_chainspec::OP_SEPOLIA;
use reth_optimism_node::OpNode;
use reth_rpc_api::{EthConfigApiClient, servers::AdminApiServer};
use reth_tasks::Runtime;

// <https://github.com/paradigmxyz/reth/issues/19765>
#[tokio::test]
async fn test_admin_external_ip() -> eyre::Result<()> {
    reth_tracing::init_test_tracing();

    let exec = Runtime::test();

    let external_ip = "10.64.128.71".parse().unwrap();
    // Node setup
    let mut network_args = NetworkArgs::default()
        .with_unused_ports()
        .with_nat_resolver(NatResolver::ExternalIp(external_ip));
    network_args.discovery.discv5_port = Some(0);
    network_args.discovery.discv5_port_ipv6 = Some(0);
    let node_config = NodeConfig::test()
        .map_chain(OP_SEPOLIA.clone())
        .with_network(network_args)
        .with_rpc(RpcServerArgs::default().with_unused_ports().with_http());

    let NodeHandle { node, node_exit_future: _ } =
        NodeBuilder::new(node_config).testing_node(exec).node(OpNode::default()).launch().await?;

    let api = node.add_ons_handle.admin_api();

    let info = api.node_info().await.unwrap();

    assert_eq!(info.ip, external_ip);

    Ok(())
}

#[tokio::test]
async fn test_eth_config_endpoint_exists() -> eyre::Result<()> {
    reth_tracing::init_test_tracing();

    let exec = Runtime::test();

    // Node setup
    let network = OP_SEPOLIA.clone();
    let mut network_args = NetworkArgs::default().with_unused_ports();
    network_args.discovery.discv5_port = Some(0);
    network_args.discovery.discv5_port_ipv6 = Some(0);
    let node_config = NodeConfig::test()
        .map_chain(network.clone())
        .with_network(network_args)
        .with_rpc(RpcServerArgs::default().with_unused_ports().with_http());

    let NodeHandle { node, node_exit_future: _ } =
        NodeBuilder::new(node_config).testing_node(exec).node(OpNode::default()).launch().await?;

    let client = node.add_ons_handle.rpc_server_handles().rpc.http_client().unwrap();
    let config = client.config().await?;
    assert_eq!(config.current.chain_id, network.clone().chain_id());

    Ok(())
}

/// A contract that exists only in the executed flashblock returns its block number.
#[tokio::test]
async fn pending_call_uses_flashblock_code_and_header() -> eyre::Result<()> {
    use alloy_primitives::{Address, B256, Bytes, TxKind, U256};
    use alloy_rpc_types_eth::{BlockId, TransactionRequest};
    use reth_chain_state::ExecutedBlock;
    use reth_optimism_flashblocks::{FlashblocksListeners, PendingFlashBlock};
    use reth_optimism_primitives::{OpBlock, OpPrimitives};
    use reth_optimism_rpc::OpEthApi;
    use reth_primitives_traits::RecoveredBlock;
    use reth_rpc_api::servers::eth::{EthApiTypes, helpers::EthCall};
    use reth_rpc_eth_types::PendingBlock;
    use revm::{
        database::states::BundleState,
        state::{AccountInfo, Bytecode},
    };
    use std::{sync::Arc, time::Instant};
    use tokio::sync::{broadcast, watch};

    let chain = OP_SEPOLIA.clone();
    let config = NodeConfig::test()
        .map_chain(chain.clone())
        .with_network(NetworkArgs::default().with_unused_ports())
        .with_rpc(RpcServerArgs::default().with_unused_ports());
    let NodeHandle { node, .. } = NodeBuilder::new(config)
        .testing_node(Runtime::test())
        .node(OpNode::default())
        .launch()
        .await?;
    let (updates, receiver) = watch::channel(None);
    let listeners = FlashblocksListeners::new(
        receiver,
        broadcast::channel(1).0,
        watch::channel(None).1,
        broadcast::channel(1).0,
    );
    let api = OpEthApi::new(
        reth_rpc::EthApiBuilder::new(
            node.provider.clone(),
            node.pool.clone(),
            node.network.clone(),
            node.evm_config.clone(),
        )
        .with_rpc_converter(node.add_ons_handle.eth_api().converter().clone())
        .task_spawner(node.task_executor.clone())
        .build_inner(),
        None,
        U256::ZERO,
        Some(listeners),
    );

    let address = Address::repeat_byte(0x79);
    let request = TransactionRequest { to: Some(TxKind::Call(address)), ..Default::default() };
    let call = |at| EthCall::call(&api, request.clone().into(), Some(at), Default::default());
    assert!(call(BlockId::pending()).await?.is_empty());

    let mut header = chain.genesis_header().clone();
    let number = header.number + 1;
    header.number = number;
    header.timestamp += 2;
    header.parent_hash = chain.genesis_hash();
    // NUMBER; PUSH1 0; MSTORE; PUSH1 32; PUSH1 0; RETURN
    let code =
        Bytecode::new_raw(Bytes::from_static(&[0x43, 0x60, 0, 0x52, 0x60, 32, 0x60, 0, 0xf3]));
    let info = AccountInfo::default().with_code(code.clone());
    let state = BundleState::builder(number..=number)
        .contract(info.code_hash, code)
        .state_present_account_info(address, info)
        .build();
    let mut executed = ExecutedBlock::<OpPrimitives> {
        recovered_block: Arc::new(RecoveredBlock::new_unhashed(
            OpBlock { header, body: Default::default() },
            vec![],
        )),
        ..Default::default()
    };
    Arc::make_mut(&mut executed.execution_output).state = state;
    updates.send_replace(Some(PendingFlashBlock::new(
        PendingBlock::with_executed_block(Instant::now(), executed),
        chain.genesis_hash(),
        0,
        B256::ZERO,
        false,
    )));
    assert_eq!(call(BlockId::pending()).await?.as_ref(), &U256::from(number).to_be_bytes::<32>());
    assert!(call(BlockId::latest()).await?.is_empty());
    Ok(())
}
