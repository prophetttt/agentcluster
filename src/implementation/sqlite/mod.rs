//! SQLite 节点运行态存储适配器。只存短暂执行状态，不保存任何用户文件、S3 地址或凭据。

pub mod instances;
pub mod leases;
pub mod migrations;
pub mod network;
pub mod node;
pub mod outbox;
pub mod resources;

use crate::{
    application::{
        leases::{LeaseError, LeaseStore, Reservation},
        lifecycle::LifecycleStore,
        outbox::OutboxStore,
        runtime::InstanceHandle,
        tenants::TenantStore,
    },
    concept::{
        Failure,
        artifact::PublishedArtifact,
        environment::Environment,
        events::{DeliveryDecision, DueRunEvent, OutboxEventView, OutboxQueue},
        ids,
        lease::{EnvironmentInput, EnvironmentStatus, LeaseIdentity, NodeStats},
        resources::{Limits, Quota, TenantResourcesView},
    },
};
use rusqlite::Connection;
use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};

pub(super) fn db_err<E>(_: E) -> Failure {
    Failure::Storage
}

#[derive(Clone)]
pub struct SqliteStore {
    db: Arc<Mutex<Connection>>,
    ip_pool: Option<String>,
}

impl SqliteStore {
    pub fn open(path: &Path, ip_pool: Option<String>) -> rusqlite::Result<Self> {
        let conn = migrations::open(path)?;
        Ok(Self::from_connection(conn, ip_pool))
    }

    pub fn from_connection(conn: Connection, ip_pool: Option<String>) -> Self {
        Self {
            db: Arc::new(Mutex::new(conn)),
            ip_pool,
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, Failure> {
        self.db.lock().map_err(db_err)
    }
}

impl LeaseStore for SqliteStore {
    fn reserve(
        &self,
        input: EnvironmentInput,
        environment: Environment,
    ) -> Result<Reservation, Failure> {
        let mut db = self.lock()?;
        instances::reap(&db).map_err(db_err)?;
        leases::prepare_environment(&mut db, input, environment, self.ip_pool.as_deref())
    }

    fn activate(
        &self,
        run: &str,
        instance: &str,
        revision: &str,
        path: &str,
        deadline: i64,
    ) -> Result<(), Failure> {
        let db = self.lock()?;
        instances::mark_instance_ready(&db, instance, path).map_err(db_err)?;
        instances::record_revision_system_path(&db, revision, path).map_err(db_err)?;
        if let Err(err) = leases::activate_environment(&db, run) {
            let outcome = if deadline <= ids::now_secs() {
                "expired"
            } else {
                "interrupted"
            };
            let _ = leases::abort_execution_reservation(&db, run, outcome);
            return Err(err);
        }
        Ok(())
    }

    fn provision_failed(&self, run: &str, instance: &str, reason: &str) -> Result<(), Failure> {
        let db = self.lock()?;
        leases::abort_execution_reservation(&db, run, "failed").map_err(db_err)?;
        instances::mark_instance_failed(&db, instance, reason).map_err(db_err)?;
        Ok(())
    }

    fn active(&self, run: &str) -> bool {
        self.db
            .lock()
            .ok()
            .is_some_and(|db| leases::is_active(&db, run))
    }

    fn status(&self, run: &str) -> Result<EnvironmentStatus, Failure> {
        let db = self.lock()?;
        leases::get_environment(&db, run)
    }

    fn identity(&self, run: &str) -> Result<LeaseIdentity, Failure> {
        let db = self.lock()?;
        leases::identity(&db, run)
    }

    fn cancel(&self, run: &str) -> Result<(), Failure> {
        let db = self.lock()?;
        leases::cancel_environment(&db, run)
    }

    fn complete_publish(
        &self,
        run: &str,
        artifacts: &[PublishedArtifact],
    ) -> Result<(), LeaseError> {
        let mut db = self.lock()?;
        leases::complete_publish(&mut db, run, artifacts)
    }

    fn fail_leased(&self, run: &str) {
        if let Ok(db) = self.lock() {
            leases::fail_leased(&db, run);
        }
    }
}

impl TenantStore for SqliteStore {
    fn assigned_network(&self, tenant_id: &str) -> Result<Option<String>, Failure> {
        let db = self.lock()?;
        network::assigned(&db, tenant_id).map_err(db_err)
    }

    fn set_network(&self, tenant_id: &str, cidr: Option<&str>) -> Result<Option<String>, Failure> {
        let mut db = self.lock()?;
        network::set(&mut db, tenant_id, cidr)
    }

    fn resource_summary(&self, tenant_id: &str) -> Result<TenantResourcesView, Failure> {
        let db = self.lock()?;
        resources::get_summary(&db, tenant_id).map_err(db_err)
    }

    fn set_quota(&self, tenant_id: &str, quota: Quota) -> Result<TenantResourcesView, Failure> {
        let mut db = self.lock()?;
        resources::set_quota(&mut db, tenant_id, quota)?;
        resources::get_summary(&db, tenant_id).map_err(db_err)
    }

    fn begin_resize(
        &self,
        tenant_id: &str,
        instance_id: &str,
        next: Limits,
    ) -> Result<InstanceHandle, Failure> {
        let mut db = self.lock()?;
        let (container_name, _, _) =
            resources::begin_resize(&mut db, tenant_id, instance_id, next)?;
        Ok(InstanceHandle {
            instance_id: instance_id.to_owned(),
            container_name,
        })
    }

    fn finish_resize(&self, instance_id: &str, applied: Option<Limits>) -> Result<(), Failure> {
        let db = self.lock()?;
        resources::finish_resize(&db, instance_id, applied).map_err(db_err)
    }
}

impl OutboxStore for SqliteStore {
    fn list_events(
        &self,
        queue: Option<OutboxQueue>,
        state_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<OutboxEventView>, Failure> {
        let db = self.lock()?;
        outbox::list_events(&db, queue, state_filter, limit)
    }

    fn replay_event(&self, event_id: &str) -> Result<OutboxEventView, Failure> {
        let mut db = self.lock()?;
        outbox::replay_event(&mut db, event_id)
    }

    fn dispose_event(&self, event_id: &str) -> Result<(), Failure> {
        let mut db = self.lock()?;
        outbox::dispose_event(&mut db, event_id)
    }

    fn due_events(&self, now: i64, limit: usize) -> Vec<DueRunEvent> {
        self.db
            .lock()
            .ok()
            .map(|db| outbox::due_events(&db, now, limit))
            .unwrap_or_default()
    }

    fn record_decision(
        &self,
        event_id: &str,
        attempts: u32,
        now: i64,
        decision: &DeliveryDecision,
    ) {
        if let Ok(db) = self.db.lock() {
            outbox::record_decision(&db, event_id, attempts, now, decision);
        }
    }
}

impl LifecycleStore for SqliteStore {
    fn init_and_recover(&self, node_id: &str) -> Result<Vec<InstanceHandle>, Failure> {
        let db = self.lock()?;
        node::set_node_id(&db, node_id).map_err(db_err)?;
        instances::recover_on_startup(&db).map_err(db_err)
    }

    fn node_status(&self) -> Result<(bool, NodeStats), Failure> {
        let db = self.lock()?;
        let draining = node::is_draining(&db).map_err(db_err)?;
        let stats = node::node_stats(&db).map_err(db_err)?;
        Ok((draining, stats))
    }

    fn set_drain(&self, draining: bool) -> Result<NodeStats, Failure> {
        let db = self.lock()?;
        node::set_draining(&db, draining).map_err(db_err)?;
        node::node_stats(&db).map_err(db_err)
    }

    fn reap_and_collect_retired(&self) -> Vec<InstanceHandle> {
        self.db
            .lock()
            .ok()
            .and_then(|db| {
                let _ = instances::reap(&db);
                instances::retired_containers(&db).ok()
            })
            .unwrap_or_default()
    }

    fn retire_idle_instances(
        &self,
        tenant_id: &str,
        pool_key: Option<&str>,
        instance_id: Option<&str>,
    ) -> Result<Vec<InstanceHandle>, Failure> {
        let mut db = self.lock()?;
        instances::retire_idle_instances(&mut db, tenant_id, pool_key, instance_id)
    }

    fn mark_instance_stopped(&self, instance_id: &str) {
        if let Ok(db) = self.db.lock() {
            let _ = instances::mark_instance_stopped(&db, instance_id);
        }
    }
}
