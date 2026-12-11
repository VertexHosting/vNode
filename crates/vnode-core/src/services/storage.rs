use std::{collections::HashMap, error::Error, fs, path::Path};

use vnode_db::repository::Repository;
use vnode_incus::{IncusClient, StoragePool};

use super::quota_mount;
use crate::{
    env::{Env, IncusStorageDriver},
    host_checks,
};

const LVM_USE_THINPOOL: &str = "lvm.use_thinpool";
type StorageError = Box<dyn Error + Send + Sync>;

struct Setup<'env> {
    new_driver: IncusStorageDriver,
    source: Option<&'env str>,
    thin: Option<bool>,
    quota_size: Option<u64>,
}

fn validate_setup<'env>(
    env: &'env Env,
    pool: Option<&StoragePool>,
    pool_seen: bool,
) -> Result<Setup<'env>, StorageError> {
    let name = &env.incus_storage_pool;
    let driver = env.incus_storage_driver;
    let source = env.incus_storage_source.as_deref();
    let lvm_thin = env.incus_storage_lvm_thin;

    if name.is_empty() || matches!(name.as_str(), "." | "..") || name.contains('/') {
        return Err("INCUS_STORAGE_POOL must be a valid Incus pool name".into());
    }
    if matches!(
        driver,
        Some(IncusStorageDriver::Lvm | IncusStorageDriver::Zfs)
    ) && source.is_some()
    {
        return Err("Leave INCUS_STORAGE_SOURCE unset for automatic LVM or ZFS setup. To use a specific backing device, select an existing Incus pool by name.".into());
    }
    if source.is_some_and(|path| !Path::new(path).is_absolute()) {
        return Err("INCUS_STORAGE_SOURCE must be an absolute path".into());
    }

    let new_driver = driver.unwrap_or(IncusStorageDriver::Dir);
    let effective_driver = pool.map_or(new_driver.as_str(), |pool| &pool.driver);
    if pool.is_none() && pool_seen {
        return Err(format!("Incus storage pool {name:?} is missing. Restore the original pool before starting vNode.").into());
    }
    if lvm_thin.is_some() && effective_driver != "lvm" {
        return Err("INCUS_STORAGE_LVM_THIN applies only to LVM pools".into());
    }
    let thin = lvm_thin
        .or_else(|| (pool.is_none() && new_driver == IncusStorageDriver::Lvm).then_some(false));
    let quota_size = env.incus_storage_dir_quota_size_gib;
    if quota_size.is_some() {
        if effective_driver != "dir"
            || driver.is_some_and(|driver| driver != IncusStorageDriver::Dir)
        {
            return Err("INCUS_STORAGE_DIR_QUOTA_SIZE_GIB applies only to directory pools".into());
        }
        if source.is_none() {
            return Err(
                "Set INCUS_STORAGE_SOURCE to a dedicated mount path for the quota filesystem"
                    .into(),
            );
        }
    } else if pool.is_none() && new_driver == IncusStorageDriver::Dir && source.is_none() {
        return Err(format!("Incus storage pool {name:?} does not exist. Choose an existing pool, set INCUS_STORAGE_SOURCE for a directory pool, or choose lvm or zfs with INCUS_STORAGE_DRIVER.").into());
    }
    Ok(Setup {
        new_driver,
        source,
        thin,
        quota_size,
    })
}

fn validate_pool(
    env: &Env,
    pool: &StoragePool,
    source: Option<&str>,
    requested_lvm_thin: Option<bool>,
) -> Result<(), StorageError> {
    let name = &env.incus_storage_pool;
    let driver = env.incus_storage_driver;
    if let Some(driver) = driver
        && pool.driver != driver.as_str()
    {
        return Err(format!(
            "Incus storage pool {name:?} uses driver {:?}; INCUS_STORAGE_DRIVER is set to {:?}",
            pool.driver,
            driver.as_str()
        )
        .into());
    }

    if pool.status != "Created" {
        return Err(format!(
            "Incus storage pool {name:?} is unavailable ({})",
            pool.status
        )
        .into());
    }
    if let Some(requested_thin) = requested_lvm_thin {
        // Incus enables thin provisioning when the setting is absent.
        let actual_thin = !pool.config.get(LVM_USE_THINPOOL).is_some_and(|value| {
            matches!(
                value.to_ascii_lowercase().as_str(),
                "false" | "no" | "0" | "off"
            )
        });
        if actual_thin != requested_thin {
            return Err(format!("Incus storage pool {name:?} has {LVM_USE_THINPOOL}={actual_thin}, but INCUS_STORAGE_LVM_THIN is {requested_thin}. Choose a pool with the requested provisioning mode.").into());
        }
    }
    if let Some(source) = source {
        let expected = Path::new(source).canonicalize()?;
        let actual = pool
            .config
            .get("source")
            .and_then(|path| Path::new(path).canonicalize().ok());
        if actual.as_deref() != Some(&expected) {
            return Err(format!(
                "Incus storage pool {name:?} does not use INCUS_STORAGE_SOURCE={source:?}"
            )
            .into());
        }
    }

    Ok(())
}

fn quota_pool_source(pool: Option<&StoragePool>) -> Result<Option<&str>, StorageError> {
    pool.map(|pool| {
        pool.config
            .get("source")
            .map(String::as_str)
            .ok_or_else(|| "Existing directory pool has no source path".into())
    })
    .transpose()
}

pub(crate) async fn check_pool(
    incus: &IncusClient,
    env: &Env,
    pool_seen: bool,
    storage_drivers: &[String],
) -> Result<String, StorageError> {
    let name = &env.incus_storage_pool;
    let pool = incus.storage_pool(name).await?;
    let setup = validate_setup(env, pool.as_ref(), pool_seen)?;
    if let Some(pool) = &pool {
        validate_pool(
            env,
            pool,
            setup.source.filter(|_| setup.quota_size.is_none()),
            setup.thin,
        )?;
    } else if !storage_drivers
        .iter()
        .any(|driver| driver == setup.new_driver.as_str())
    {
        return Err(format!(
            "Incus does not have the {} storage driver available",
            setup.new_driver.as_str()
        )
        .into());
    }

    if let (Some(size), Some(source)) = (setup.quota_size, setup.source) {
        quota_mount::preflight(source, size, quota_pool_source(pool.as_ref())?)?;
    } else if let (None, Some(source)) = (&pool, setup.source) {
        let path = Path::new(source);
        host_checks::check_creatable_directory(path)?;
        if path.try_exists()? && fs::read_dir(path)?.next().transpose()?.is_some() {
            return Err(format!("New Incus storage pool source {path:?} must be empty").into());
        }
    }

    Ok(match pool {
        Some(pool) => format!("{name} ({})", pool.driver),
        None => format!(
            "{name} ({}) will be created on startup",
            setup.new_driver.as_str()
        ),
    })
}

pub(super) async fn prepare_pool(
    incus: &IncusClient,
    db: &Repository,
    env: &Env,
) -> Result<(), StorageError> {
    let name = &env.incus_storage_pool;
    let existing = incus.storage_pool(name).await?;
    let pool_seen = existing.is_none() && db.storage.pool_seen(name).await?;
    let setup = validate_setup(env, existing.as_ref(), pool_seen)?;
    if let Some(pool) = &existing {
        validate_pool(
            env,
            pool,
            setup.source.filter(|_| setup.quota_size.is_none()),
            setup.thin,
        )?;
    }
    let quota_source = match (setup.quota_size, setup.source) {
        (Some(size), Some(source)) => Some(quota_mount::prepare(
            source,
            size,
            quota_pool_source(existing.as_ref())?,
        )?),
        _ => None,
    };
    let source = quota_source.as_deref().or(setup.source);
    let pool = match existing {
        Some(pool) => pool,
        None => {
            let config = match setup.new_driver {
                IncusStorageDriver::Dir => {
                    let source = source.expect("validated directory pool source");
                    fs::create_dir_all(source)?;
                    HashMap::from([("source", source)])
                }
                IncusStorageDriver::Lvm => {
                    let thin = if setup.thin == Some(true) {
                        "true"
                    } else {
                        "false"
                    };
                    HashMap::from([(LVM_USE_THINPOOL, thin)])
                }
                IncusStorageDriver::Zfs => HashMap::new(),
            };
            incus
                .create_storage_pool(name, setup.new_driver.as_str(), config)
                .await?;
            incus
                .storage_pool(name)
                .await?
                .ok_or_else(|| format!("Incus storage pool {name:?} disappeared after creation"))?
        }
    };
    validate_pool(env, &pool, source, setup.thin)?;
    db.storage.record_pool(name).await?;
    tracing::info!(pool = name, "Using Incus storage pool for new instances");
    Ok(())
}
