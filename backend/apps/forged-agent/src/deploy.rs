use crate::{
    Agent, artifact,
    docker::{self, Container},
    release::{Run, Snapshot},
    remove, save, valid_hash,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

const SERVER_FAILED: &str = "failed-pipeline";
const WEB_FAILED: &str = "failed-web-pipeline";

#[derive(Serialize, Deserialize)]
struct Transaction {
    previous: String,
    previous_web: String,
    server_run: Option<u64>,
    web_run: Option<u64>,
}
impl Transaction {
    fn candidate(&self, name: &str) -> String {
        format!("{name}-candidate-{}", &self.previous[..12])
    }
    fn backup(&self, name: &str) -> String {
        format!("{name}-previous-{}", &self.previous[..12])
    }
}

fn active(web: &Path) -> Result<String> {
    let target = fs::read_link(web.join("current"))?;
    let sha = target.to_str().context("invalid Web path")?;
    ensure!(
        valid_hash(sha) && web.join(sha).join("index.html").is_file(),
        "invalid Web release"
    );
    Ok(sha.into())
}
fn switch(web: &Path, sha: &str) -> Result<()> {
    ensure!(
        valid_hash(sha) && web.join(sha).join("index.html").is_file(),
        "invalid Web target"
    );
    let next = web.join("next");
    remove(&next)?;
    symlink(sha, &next)?;
    fs::rename(next, web.join("current"))?;
    fs::File::open(web)?.sync_all()?;
    Ok(())
}
fn prune(web: &Path, keep: [&str; 2]) -> Result<()> {
    for entry in fs::read_dir(web)? {
        let entry = entry?;
        let file = entry.file_name();
        let Some(name) = file.to_str() else { continue };
        if valid_hash(name) && !keep.contains(&name) && entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

impl Agent {
    pub fn transaction_path(&self) -> PathBuf {
        self.config.state.join("transaction.json")
    }
    fn finish(&self) -> Result<()> {
        remove(&self.transaction_path())?;
        fs::File::open(&self.config.state)?.sync_all()?;
        Ok(())
    }
    pub async fn recover(&self) -> Result<()> {
        let path = self.transaction_path();
        if !path.try_exists()? {
            return Ok(());
        }
        let tx: Transaction = serde_json::from_slice(&fs::read(path)?)?;
        ensure!(
            tx.previous.len() == 64 && valid_hash(&tx.previous),
            "invalid rollback id"
        );
        let name = &self.config.service;
        let previous = self
            .docker
            .inspect(&tx.previous)
            .await?
            .context("rollback container missing")?;
        let renamed = previous.raw["Name"] == format!("/{}", tx.backup(name));
        ensure!(
            previous.raw["Name"] == format!("/{name}") || renamed,
            "unexpected rollback container"
        );
        if tx.web_run.is_some() {
            switch(&self.web, &tx.previous_web)?
        }
        if tx.server_run.is_some() {
            for target in [name.clone(), tx.candidate(name)] {
                if let Some(c) = self.docker.inspect(&target).await?
                    && c.id != tx.previous
                {
                    ensure!(
                        c.raw["Config"]["Labels"]["dev.forged.agent.previous"] == tx.previous,
                        "refusing to replace unmanaged container"
                    );
                    docker::command(&["rm", "--force", &c.id], 30).await?;
                }
            }
            if renamed {
                docker::command(&["rename", &tx.previous, name], 10).await?;
            }
        }
        if !previous.running {
            docker::start(&tx.previous).await?
        }
        self.wait_ready(&tx.previous).await?;
        self.api.verify_home(&self.web).await?;
        for (marker, run) in [(SERVER_FAILED, tx.server_run), (WEB_FAILED, tx.web_run)] {
            if let Some(id) = run {
                save(&self.config.state.join(marker), id.to_string().as_bytes())?
            }
        }
        self.finish()?;
        eprintln!(
            "restored previous server {} and Web {}",
            tx.previous, tx.previous_web
        );
        Ok(())
    }
    async fn activate(
        &self,
        current: &Container,
        tx: &Transaction,
        image: Option<&str>,
        web: Option<&str>,
    ) -> Result<()> {
        let service = &self.config.service;
        let id = if let Some(image) = image {
            let candidate = self.create(current, image, &tx.candidate(service)).await?;
            let Some(mut guard) = docker::drain(&current.id).await? else {
                docker::command(&["rm", &candidate], 15).await?;
                return self.finish();
            };
            ensure!(
                self.container().await?.same(current) && guard.try_wait()?.is_none(),
                "CI admission changed"
            );
            docker::stop(&current.id).await?;
            drop(guard);
            docker::command(&["rename", &current.id, &tx.backup(service)], 10).await?;
            docker::command(&["rename", &candidate, service], 10).await?;
            candidate
        } else {
            current.id.clone()
        };
        if let Some(sha) = web {
            switch(&self.web, sha)?
        }
        if image.is_some() {
            docker::start(&id).await?
        }
        self.wait_ready(&id).await?;
        self.api.verify_home(&self.web).await?;
        self.finish()?;
        if let Some(sha) = web {
            remove(&self.config.state.join(WEB_FAILED))?;
            prune(&self.web, [sha, &tx.previous_web])?;
        }
        if image.is_some() {
            remove(&self.config.state.join(SERVER_FAILED))?
        }
        println!(
            "activated server {id}, Web {}",
            web.unwrap_or(&tx.previous_web)
        );
        Ok(())
    }
    async fn install(
        &self,
        current: &Container,
        tx: &Transaction,
        image: Option<&str>,
        web: Option<&str>,
    ) -> Result<()> {
        ensure!(
            self.container().await?.same(current) && active(&self.web)? == tx.previous_web,
            "deployment changed during preparation"
        );
        save(&self.transaction_path(), &serde_json::to_vec(tx)?)?;
        if let Err(e) = self.activate(current, tx, image, web).await {
            self.recover().await.context("deployment recovery failed")?;
            return Err(e);
        }
        Ok(())
    }
    pub(crate) async fn prepare(
        &self,
        s: &Snapshot,
        run: &Run,
        check: bool,
    ) -> Result<Option<tempfile::TempDir>> {
        let Some(a) = self.api.approved(&s.head, run).await? else {
            return Ok(None);
        };
        let work = if run.web() && !check {
            tempfile::tempdir_in(&self.web)?
        } else {
            tempfile::tempdir()?
        };
        self.api.extract(work.path(), &a, run).await?;
        Ok(Some(work))
    }
    pub async fn check(&self) -> Result<()> {
        ensure!(
            !self.transaction_path().try_exists()?,
            "unfinished transaction"
        );
        let c = self.container().await?;
        c.options(&self.config, &self.web)?;
        ensure!(
            c.running && self.api.live().await && self.api.ready().await,
            "service not healthy"
        );
        let web = active(&self.web)?;
        self.api.verify_home(&self.web).await?;
        let snapshot = self.api.snapshot().await?;
        println!(
            "agent={}",
            option_env!("FORGED_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
        );
        for run in [snapshot.backend.as_ref(), snapshot.web.as_ref()] {
            let run = run.context("missing deployment pipeline")?;
            let _dir = self
                .prepare(&snapshot, run, true)
                .await?
                .context("no verified artifact for main")?;
            println!("verified {} #{} {}", run.workflow, run.id, run.commit_sha);
        }
        println!(
            "main={} server={} web={web}",
            snapshot.head,
            c.deployed().context("missing revision")?
        );
        Ok(())
    }
    fn eligible(&self, run: Option<&Run>) -> Result<bool> {
        let Some(run) = run.filter(|r| r.status == "success") else {
            return Ok(false);
        };
        let marker = self
            .config
            .state
            .join(if run.web() { WEB_FAILED } else { SERVER_FAILED });
        Ok(!marker.try_exists()? || fs::read_to_string(marker)?.trim() != run.id.to_string())
    }
    pub async fn update(&self) -> Result<()> {
        let current = self.container().await?;
        if !current.running || current.paused || current.restarting {
            return Ok(());
        }
        current.options(&self.config, &self.web)?;
        let old = active(&self.web)?;
        let s = self.api.snapshot().await?;
        let backend = s
            .backend
            .as_ref()
            .filter(|r| Some(r.commit_sha.as_str()) != current.deployed());
        let web = s.web.as_ref().filter(|r| r.commit_sha != old);
        let paired = web
            .zip(backend)
            .is_some_and(|(w, b)| w.commit_sha == b.commit_sha);
        let server_ok = self.eligible(backend)?;
        let web_ok = self.eligible(web)?;
        if paired && !(server_ok && web_ok) {
            return Ok(());
        }
        if !paired && web_ok {
            let result = self.deploy(&current, &old, &s, None, web).await;
            if !server_ok || self.transaction_path().try_exists()? {
                return result;
            }
            if let Err(error) = result {
                eprintln!("Web deployment: {error:#}")
            }
        }
        if !server_ok {
            return Ok(());
        }
        self.deploy(
            &current,
            &active(&self.web)?,
            &s,
            backend,
            web.filter(|_| paired),
        )
        .await
    }
    async fn deploy(
        &self,
        current: &Container,
        old: &str,
        s: &Snapshot,
        server: Option<&Run>,
        web: Option<&Run>,
    ) -> Result<()> {
        let image = if let Some(run) = server {
            if docker::drain(&current.id).await?.is_none() {
                return Ok(());
            }
            let Some(work) = self.prepare(s, run, false).await? else {
                return Ok(());
            };
            let tag = format!("{}-ci:{}", self.config.service, run.commit_sha);
            docker::build(work.path(), &run.commit_sha, &tag).await?;
            if !docker::schema_matches(current, &tag).await? {
                save(
                    &self.config.state.join(SERVER_FAILED),
                    run.id.to_string().as_bytes(),
                )?;
                anyhow::bail!("database change requires manual backup and upgrade")
            }
            Some(tag)
        } else {
            None
        };
        if let Some(run) = web {
            let Some(work) = self.prepare(s, run, false).await? else {
                return Ok(());
            };
            let site = work.path().join("site");
            artifact::retain_assets(&self.web.join("current"), &site)?;
            let destination = self.web.join(&run.commit_sha);
            ensure!(active(&self.web)? == old, "Web release changed");
            if destination.try_exists()? {
                fs::remove_dir_all(&destination)?
            }
            fs::rename(site, destination)?;
        }
        let _guard = self.transition.lock().await;
        if self.api.snapshot().await? != *s {
            return Ok(());
        }
        let tx = Transaction {
            previous: current.id.clone(),
            previous_web: old.to_owned(),
            server_run: server.map(|r| r.id),
            web_run: web.map(|r| r.id),
        };
        self.install(
            current,
            &tx,
            image.as_deref(),
            web.map(|r| r.commit_sha.as_str()),
        )
        .await
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::Config;
    use clap::Parser;

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL Forge host with two Web releases"]
    async fn isolated_deployment() -> Result<()> {
        let config = Config::try_parse_from(["forged-agent"])?;
        ensure!(
            config.service.starts_with("forged-agent-test-")
                && config.http_port != 18080
                && config.state != Path::new("/var/lib/forged-ci-update"),
            "refusing non-test installation"
        );
        let agent = Agent::new(config).await?;
        let current = agent.container().await?;
        let options = current.options(&agent.config, &agent.web)?;
        ensure!(
            options
                .iter()
                .filter(|arg| arg.starts_with("127.0.0.1:"))
                .count()
                == 2,
            "test requires loopback ports"
        );
        agent.api.snapshot().await?;
        let image = current.raw["Config"]["Image"]
            .as_str()
            .context("missing image")?;
        ensure!(
            docker::schema_matches(&current, image).await?,
            "unexpected schema drift"
        );
        let old = active(&agent.web)?;
        let new = fs::read_dir(&agent.web)?
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|s| valid_hash(s) && s != &old)
            .context("second release missing")?;
        let tx = Transaction {
            previous: current.id.clone(),
            previous_web: old.clone(),
            server_run: Some(1),
            web_run: Some(2),
        };
        let name = &agent.config.service;
        save(&agent.transaction_path(), &serde_json::to_vec(&tx)?)?;
        let candidate = agent.create(&current, image, &tx.candidate(name)).await?;
        docker::stop(&current.id).await?;
        docker::command(&["rename", &current.id, &tx.backup(name)], 10).await?;
        docker::command(&["rename", &candidate, name], 10).await?;
        switch(&agent.web, &new)?;
        agent.recover().await?;
        ensure!(
            agent.container().await?.id == current.id && active(&agent.web)? == old,
            "failed joint recovery"
        );
        ensure!(
            agent.docker.inspect(&candidate).await?.is_none(),
            "candidate retained"
        );
        ensure!(
            agent.config.state.join(SERVER_FAILED).is_file()
                && agent.config.state.join(WEB_FAILED).is_file(),
            "missing failure markers"
        );
        agent
            .install(&agent.container().await?, &tx, Some(image), Some(&new))
            .await?;
        ensure!(
            agent.container().await?.id != current.id && active(&agent.web)? == new,
            "deployment did not switch"
        );
        ensure!(
            !agent.transaction_path().exists()
                && !agent.config.state.join(SERVER_FAILED).exists()
                && !agent.config.state.join(WEB_FAILED).exists(),
            "unfinished deployment"
        );
        agent.api.snapshot().await?;
        Ok(())
    }
}
