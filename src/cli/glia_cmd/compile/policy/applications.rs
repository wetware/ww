//! Keep tool bytes and the standard library out of the login path. The
//! issuer constructs Lazy only after Terminal commits the policy decision.
use super::*;
use tokio::sync::OnceCell;
use ww::launcher::issuance::ApplicationImages;

#[derive(Clone, Copy)]
enum Role {
    Compile(Mode),
    Shell([u8; 32], Cid),
}

impl Role {
    fn paths(&self) -> &'static [&'static str] {
        match self {
            Self::Compile(Mode::Source) => &PATHS,
            Self::Compile(Mode::Wat) => &WAT_PATHS,
            Self::Shell(..) => &[shell::PATH],
        }
    }
}

pub(in super::super) fn provider(
    installed: Arc<Installed>,
    host: VerifyingKey,
    shell: Option<Cid>,
    paired: Option<(Generation, Program)>,
) -> Arc<ww::launcher::issuance::Applications> {
    Arc::new(move |issuer, recipient| {
        if let Some((generation, _)) = &paired {
            if recipient != host || !generation.matches(issuer.guard()) {
                return Vec::new();
            }
        }
        let guard = issuer.guard();
        let Some(root) = guard.receiver.borrow().root else {
            return Vec::new();
        };
        let policy = SourcePolicy {
            installed: installed.clone(),
            guard: guard.clone(),
            descriptor: installed.descriptor(),
            root,
            recipient,
        };
        let mut grants = Vec::new();
        let mut add = |name, role: Role| {
            let pins = match role
                .paths()
                .iter()
                .map(|path| installed.pin(path))
                .collect::<Result<Vec<_>>>()
            {
                Ok(pins) => pins,
                Err(error) => {
                    if let Role::Compile(mode) = role {
                        let cause =
                            admission::AdmissionCause::resolve(admission::issuer_cause(&error));
                        tracing::warn!(cause = cause.identifier(), %error, "Installed application unavailable");
                        grants.push((name, admission::broken(mode.grant(), cause).client));
                    }
                    return;
                }
            };
            let policy = policy.clone();
            let mut pending = None;
            let mut accepted = None;
            if let (Role::Compile(Mode::Source), Some((generation, Program::Accepted))) =
                (role, &paired)
            {
                match program::issue(generation, &policy, issuer) {
                    Ok((target, command)) => {
                        pending = Some(target);
                        accepted = Some(command);
                    }
                    Err(error) => tracing::warn!(%error, "Accepted program withheld"),
                }
            }
            if let Ok(client) = issuer.application(pins, move |images| Lazy {
                policy,
                images,
                role,
                ready: OnceCell::new(),
                receipt: pending.map(program::Pending::activate).unwrap_or_default(),
            }) {
                grants.push((name, client.client));
                if let Some(command) = accepted {
                    grants.push((COMMAND, command.client));
                }
            }
        };
        if paired.is_some() || PATHS.iter().any(|path| installed.image(path).is_some()) {
            add(GRANT, Role::Compile(Mode::Source));
            add(WAT_GRANT, Role::Compile(Mode::Wat));
        }
        if let Some(cid) = shell {
            add(shell::NAME, Role::Shell(host.to_bytes(), cid));
        }
        grants
    })
}

struct Lazy {
    policy: SourcePolicy,
    images: ApplicationImages,
    role: Role,
    ready: OnceCell<Ready>,
    receipt: program::Receipt,
}

enum Ready {
    Compile(Rc<binding::Bound>),
    Shell(Rc<shell::Shell>),
}

impl Lazy {
    async fn acquire(&self) -> Result<Ready> {
        let images = &self.images;
        Ok(match self.role {
            Role::Compile(mode) => {
                let tools = self.policy.acquire(mode, images).await?;
                Ready::Compile(Rc::new(binding::Bound(
                    Rc::new(tools),
                    self.receipt.clone(),
                )))
            }
            Role::Shell(host, cid) => Ready::Shell(Rc::new(
                shell::acquire(&self.policy, host, cid, images).await?,
            )),
        })
    }

    async fn ready(&self) -> capnp::Result<&Ready> {
        self.policy.guard.check()?;
        self.ready
            .get_or_try_init(|| self.acquire())
            .await
            .map_err(|error| {
                tracing::warn!(%error, "Installed application unavailable");
                capnp::Error::failed("installed application unavailable".into())
            })
    }
}

impl executor::Server for Lazy {
    async fn executable_cid(
        self: Rc<Self>,
        p: executor::ExecutableCidParams,
        r: executor::ExecutableCidResults,
    ) -> capnp::Result<()> {
        match self.ready().await? {
            Ready::Compile(bound) => bound.clone().executable_cid(p, r).await,
            Ready::Shell(shell) => shell.clone().executable_cid(p, r).await,
        }
    }

    async fn spawn(
        self: Rc<Self>,
        p: executor::SpawnParams,
        r: executor::SpawnResults,
    ) -> capnp::Result<()> {
        match self.ready().await? {
            Ready::Compile(bound) => bound.clone().spawn(p, r).await,
            Ready::Shell(shell) => shell.clone().spawn(p, r).await,
        }
    }
}
