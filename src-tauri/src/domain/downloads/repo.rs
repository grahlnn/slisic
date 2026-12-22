use super::model::{CollectionSourceKind, DownloadLeafStatus, DownloadTask, DownloadTaskStatus};
use anyhow::Result;
use appdb::Crud;
use appdb::connection::get_db;
use appdb::error::{DBError, classify_db_error};
use appdb::model::meta::ModelMeta;
use std::time::Duration;
use surrealdb::types::{RecordId, Table};

const SAVE_TASK_RETRY_ATTEMPTS: usize = 6;

pub async fn save_task(task: DownloadTask) -> Result<DownloadTask> {
    let mut task = task;
    task.normalize_loaded_state();
    let mut backoff = Duration::from_millis(5);
    for attempt in 0..SAVE_TASK_RETRY_ATTEMPTS {
        match DownloadTask::save(task.clone()).await {
            Ok(mut saved) => {
                saved.normalize_loaded_state();
                return Ok(saved);
            }
            Err(error)
                if is_retryable_transaction_conflict(&error)
                    && attempt + 1 < SAVE_TASK_RETRY_ATTEMPTS =>
            {
                tokio::time::sleep(backoff).await;
                backoff = backoff.saturating_mul(2);
            }
            Err(error) => return Err(error.into()),
        }
    }

    unreachable!("save task retry loop should always return or error")
}

pub async fn get_task(id: &str) -> Result<DownloadTask> {
    let mut task = DownloadTask::get(id).await?;
    task.normalize_loaded_state();
    Ok(task)
}

pub async fn try_get_task(id: &str) -> Result<Option<DownloadTask>> {
    let db = get_db()?;
    let record = RecordId::new(DownloadTask::table_name(), id.to_string());
    let mut result = match db
        .query("SELECT VALUE id FROM $record LIMIT 1;")
        .bind(("record", record))
        .await
    {
        Ok(result) => match result.check() {
            Ok(result) => result,
            Err(error) => match DBError::from(error) {
                DBError::MissingTable(_) | DBError::NotFound => return Ok(None),
                other => return Err(other.into()),
            },
        },
        Err(error) => match classify_db_error(&error.into()) {
            DBError::MissingTable(_) | DBError::NotFound => return Ok(None),
            other => return Err(other.into()),
        },
    };

    let task_ids: Vec<RecordId> = result.take(0)?;
    match task_ids.into_iter().next() {
        Some(record) => {
            let mut task = DownloadTask::get_record(record).await?;
            task.normalize_loaded_state();
            Ok(Some(task))
        }
        None => Ok(None),
    }
}

pub async fn has_tasks() -> Result<bool> {
    match DownloadTask::exists().await {
        Ok(exists) => Ok(exists),
        Err(error) => match classify_db_error(&error) {
            DBError::MissingTable(_) => Ok(false),
            other => Err(other.into()),
        },
    }
}

pub async fn list_tasks() -> Result<Vec<DownloadTask>> {
    match DownloadTask::list().await {
        Ok(mut tasks) => {
            for task in &mut tasks {
                task.normalize_loaded_state();
            }
            tasks.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
            Ok(tasks)
        }
        Err(error) => match classify_db_error(&error) {
            DBError::MissingTable(_) => Ok(vec![]),
            other => Err(other.into()),
        },
    }
}

pub async fn list_tasks_by_statuses(statuses: &[DownloadTaskStatus]) -> Result<Vec<DownloadTask>> {
    if statuses.is_empty() {
        return Ok(vec![]);
    }

    let db = get_db()?;
    let status_values: Vec<String> = statuses
        .iter()
        .map(|status| status.as_str().to_string())
        .collect();
    let mut result = match db
        .query(
            "SELECT VALUE id FROM $table
             WHERE status IN $statuses
             ORDER BY updated_at DESC;",
        )
        .bind(("table", Table::from(DownloadTask::table_name())))
        .bind(("statuses", status_values))
        .await
    {
        Ok(result) => match result.check() {
            Ok(result) => result,
            Err(error) => match DBError::from(error) {
                DBError::MissingTable(_) => return Ok(vec![]),
                other => return Err(other.into()),
            },
        },
        Err(error) => match classify_db_error(&error.into()) {
            DBError::MissingTable(_) => return Ok(vec![]),
            other => return Err(other.into()),
        },
    };

    let task_ids: Vec<RecordId> = result.take(0)?;
    hydrate_tasks(task_ids).await
}

pub async fn has_active_tasks_for_urls(urls: &[String]) -> Result<bool> {
    if urls.is_empty() {
        return Ok(false);
    }

    let db = get_db()?;
    let active_task_statuses: Vec<String> = DownloadTaskStatus::ACTIVE
        .iter()
        .map(|status| status.as_str().to_string())
        .collect();
    let mut active_task_result = match db
        .query(
            "SELECT VALUE id FROM $table
             WHERE (url IN $urls OR collection_url IN $urls)
               AND status IN $active_statuses
             LIMIT 1;",
        )
        .bind(("table", Table::from(DownloadTask::table_name())))
        .bind(("urls", urls.to_vec()))
        .bind(("active_statuses", active_task_statuses))
        .await
    {
        Ok(result) => match result.check() {
            Ok(result) => result,
            Err(error) => match DBError::from(error) {
                DBError::MissingTable(_) => return Ok(false),
                other => return Err(other.into()),
            },
        },
        Err(error) => match classify_db_error(&error.into()) {
            DBError::MissingTable(_) => return Ok(false),
            other => return Err(other.into()),
        },
    };

    let active_task_ids: Vec<RecordId> = active_task_result.take(0)?;
    if !active_task_ids.is_empty() {
        return Ok(true);
    }

    let active_leaf_statuses: Vec<String> = DownloadLeafStatus::ACTIVE
        .iter()
        .map(|status| status.as_str().to_string())
        .collect();
    let mut active_leaf_result = match db
        .query(
            "SELECT VALUE id FROM $table
             WHERE (url IN $urls OR collection_url IN $urls)
               AND count(->has_leaf->(?)[WHERE status IN $active_leaf_statuses]) > 0
             LIMIT 1;",
        )
        .bind(("table", Table::from(DownloadTask::table_name())))
        .bind(("urls", urls.to_vec()))
        .bind(("active_leaf_statuses", active_leaf_statuses))
        .await
    {
        Ok(result) => match result.check() {
            Ok(result) => result,
            Err(error) => match DBError::from(error) {
                DBError::MissingTable(_) => return Ok(false),
                other => return Err(other.into()),
            },
        },
        Err(error) => match classify_db_error(&error.into()) {
            DBError::MissingTable(_) => return Ok(false),
            other => return Err(other.into()),
        },
    };

    let active_leaf_task_ids: Vec<RecordId> = active_leaf_result.take(0)?;
    Ok(!active_leaf_task_ids.is_empty())
}

pub async fn list_single_source_collection_tasks() -> Result<Vec<DownloadTask>> {
    let db = get_db()?;
    let mut result = match db
        .query(
            "SELECT VALUE id FROM $table
             WHERE source_kind = $source_kind
               AND collection_url != NONE
             ORDER BY updated_at DESC;",
        )
        .bind(("table", Table::from(DownloadTask::table_name())))
        .bind((
            "source_kind",
            CollectionSourceKind::Single.as_str().to_string(),
        ))
        .await
    {
        Ok(result) => match result.check() {
            Ok(result) => result,
            Err(error) => match DBError::from(error) {
                DBError::MissingTable(_) => return Ok(vec![]),
                other => return Err(other.into()),
            },
        },
        Err(error) => match classify_db_error(&error.into()) {
            DBError::MissingTable(_) => return Ok(vec![]),
            other => return Err(other.into()),
        },
    };

    let task_ids: Vec<RecordId> = result.take(0)?;
    hydrate_tasks(task_ids).await
}

async fn hydrate_tasks(task_ids: Vec<RecordId>) -> Result<Vec<DownloadTask>> {
    let mut tasks = Vec::with_capacity(task_ids.len());
    for record in task_ids {
        let mut task = DownloadTask::get_record(record).await?;
        task.normalize_loaded_state();
        tasks.push(task);
    }
    Ok(tasks)
}

pub async fn find_latest_active_task_for_url(url: &str) -> Result<Option<DownloadTask>> {
    let db = get_db()?;
    let active_statuses: Vec<String> = DownloadTaskStatus::ACTIVE
        .iter()
        .map(|status| status.as_str().to_string())
        .collect();
    let mut result = match db
        .query(
            "SELECT VALUE id FROM $table
             WHERE url = $url
               AND status IN $active_statuses
             ORDER BY updated_at DESC
             LIMIT 1;",
        )
        .bind(("table", Table::from(DownloadTask::table_name())))
        .bind(("url", url.to_string()))
        .bind(("active_statuses", active_statuses))
        .await
    {
        Ok(result) => match result.check() {
            Ok(result) => result,
            Err(error) => match DBError::from(error) {
                DBError::MissingTable(_) => return Ok(None),
                other => return Err(other.into()),
            },
        },
        Err(error) => match classify_db_error(&error.into()) {
            DBError::MissingTable(_) => return Ok(None),
            other => return Err(other.into()),
        },
    };

    let task_ids: Vec<RecordId> = result.take(0)?;
    match task_ids.into_iter().next() {
        Some(record) => {
            let mut task = DownloadTask::get_record(record).await?;
            task.normalize_loaded_state();
            Ok(Some(task))
        }
        None => Ok(None),
    }
}

#[cfg(test)]
pub async fn mark_interrupted_tasks() -> Result<Vec<DownloadTask>> {
    let tasks = list_tasks().await?;
    let mut updated = Vec::new();

    for mut task in tasks {
        if !task.status.is_active() {
            continue;
        }

        task.mark_interrupted();
        updated.push(save_task(task).await?);
    }

    Ok(updated)
}

pub(crate) fn is_retryable_transaction_conflict(error: &anyhow::Error) -> bool {
    let text = error.to_string();
    text.contains("Transaction conflict")
        || text.contains("write conflict")
        || text.contains("failed transaction")
}
