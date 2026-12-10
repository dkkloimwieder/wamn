//! Pooled guest connections, their prepared statements and the login budget.

use std::error::Error as _;
use std::fmt;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use deadpool::managed::{Manager, Metrics, Object, Pool, RecycleError, RecycleResult};
use deadpool_postgres::ClientWrapper;
use hashlink::LinkedHashMap;
use sqlx::PgPool;
use tokio::sync::{Notify, futures::Notified, watch};
use tokio::time::Instant;
use tokio_postgres::{Client, Connection, Socket, Statement, tls::MakeTlsConnect, types::Type};
use tokio_postgres_rustls::MakeRustlsConnect;
use tracing::Instrument as _;

use crate::guest_connect::GuestLogin;
use crate::pool::PoolDrain;

const IDLE_LIFETIME: Duration = Duration::from_mins(10);
const SESSION_LIFETIME: Duration = Duration::from_mins(30);
/// SQLx reports a release before its connection is idle, so a waiter also checks again.
const RECHECK: Duration = Duration::from_millis(25);

pub(super) type GuestPool = Pool<GuestManager>;

/// The connections that the two clients of one login hold, within one size.
///
/// The authorization client (SQLx) and the statement client (tokio-postgres)
/// share the login's size and its role connection limit. A checkout reserves
/// a place under a short lock; connecting, pinging and closing happen outside
/// it, and a release wakes the waiters. When the budget is full and the other
/// client has an idle session, that session closes and gives its place. With
/// a size of one, each switch between the two clients of one login costs that
/// close and a new connection: TCP, TLS, startup, authentication and the
/// statement timeout setup, and the guest client prepares its statements again.
pub(super) struct LoginBudget {
    pub(super) reads: PgPool,
    size: usize,
    state: Mutex<BudgetState>,
    released: Arc<Notify>,
}

impl fmt::Debug for LoginBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginBudget")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct BudgetState {
    /// Guest sessions, from reservation until their socket task ends.
    guest: usize,
    /// SQLx checkouts that can open a connection.
    opening: usize,
    /// SQLx checkouts that take an idle connection.
    taking: usize,
}

/// The guest client cannot open a session until a place is released.
#[derive(Debug)]
struct LoginBudgetFull;

impl fmt::Display for LoginBudgetFull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the login's connection budget is in use")
    }
}

impl std::error::Error for LoginBudgetFull {}

/// One guest session's place in the budget.
struct GuestPlace(Arc<LoginBudget>);

impl Drop for GuestPlace {
    fn drop(&mut self) {
        self.0.state().guest -= 1;
        self.0.released.notify_waiters();
    }
}

#[derive(Clone, Copy)]
enum ReadStep {
    Take,
    Open,
}

/// An authorization checkout's place until SQLx returns its connection.
struct ReadPlace<'a>(&'a LoginBudget, ReadStep);

impl Drop for ReadPlace<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        match self.1 {
            ReadStep::Take => state.taking -= 1,
            ReadStep::Open => state.opening -= 1,
        }
        drop(state);
        self.0.released.notify_waiters();
    }
}

impl LoginBudget {
    pub(super) fn new(reads: PgPool, size: usize, released: Arc<Notify>) -> Self {
        Self {
            reads,
            size,
            state: Mutex::default(),
            released,
        }
    }

    fn state(&self) -> MutexGuard<'_, BudgetState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn has_room(&self, state: &BudgetState) -> bool {
        self.reads.size() as usize + state.guest + state.opening < self.size
    }

    fn reserve_guest(self: &Arc<Self>) -> Result<GuestPlace, LoginBudgetFull> {
        let mut state = self.state();
        if !self.has_room(&state) {
            return Err(LoginBudgetFull);
        }
        state.guest += 1;
        Ok(GuestPlace(Arc::clone(self)))
    }

    async fn wait(released: Pin<&mut Notified<'_>>) {
        tokio::select! {
            () = released => {}
            () = tokio::time::sleep(RECHECK) => {}
        }
    }

    /// Check out a guest session. An idle authorization session gives its place.
    pub(super) async fn acquire_guest(
        &self,
        statements: &GuestPool,
    ) -> anyhow::Result<GuestConnection> {
        loop {
            let mut released = std::pin::pin!(self.released.notified());
            released.as_mut().enable();
            match GuestConnection::acquire(statements).await {
                Err(error) if error.is::<LoginBudgetFull>() => {}
                result => return result,
            }
            let idle = {
                let state = self.state();
                if self.reads.num_idle() > state.taking {
                    self.reads.try_acquire()
                } else {
                    None
                }
            };
            match idle {
                Some(connection) => drop(connection.close().await),
                None => Self::wait(released).await,
            }
        }
    }

    /// Check out an authorization session. An idle guest session gives its place.
    pub(super) async fn acquire_read(
        &self,
        statements: &GuestPool,
    ) -> anyhow::Result<crate::Object> {
        loop {
            let mut released = std::pin::pin!(self.released.notified());
            released.as_mut().enable();
            let step = {
                let mut state = self.state();
                if self.reads.num_idle() > state.taking {
                    state.taking += 1;
                    Some(ReadStep::Take)
                } else if self.has_room(&state) {
                    state.opening += 1;
                    Some(ReadStep::Open)
                } else {
                    None
                }
            };
            if let Some(step) = step {
                let _place = ReadPlace(self, step);
                return Ok(self.reads.acquire().await?);
            }
            if close_one_idle(statements) {
                // One close frees one place: its socket task releases the place and wakes this wait.
                released.await;
            } else {
                Self::wait(released).await;
            }
        }
    }
}

pub(super) struct GuestManager {
    login: GuestLogin,
    config: tokio_postgres::Config,
    statement_timeout: String,
    ping_idle_time: Duration,
    wait: Duration,
    drain: Arc<PoolDrain>,
    retiring: watch::Receiver<bool>,
    budget: Arc<LoginBudget>,
}

/// The pool settings beside the login and its budget.
pub(super) struct GuestPoolSettings {
    pub(super) wait: Duration,
    pub(super) statement_timeout_ms: u32,
    pub(super) ping_idle_time: Duration,
    pub(super) drain: Arc<PoolDrain>,
    pub(super) retiring: watch::Receiver<bool>,
}

pub(super) fn build_guest_pool(
    login: GuestLogin,
    budget: &Arc<LoginBudget>,
    settings: GuestPoolSettings,
) -> anyhow::Result<GuestPool> {
    let wait = settings.wait;
    let manager = GuestManager {
        config: login.driver_config(),
        login,
        statement_timeout: settings.statement_timeout_ms.to_string(),
        ping_idle_time: settings.ping_idle_time,
        wait,
        drain: settings.drain,
        retiring: settings.retiring,
        budget: Arc::clone(budget),
    };
    let pool = Pool::builder(manager)
        .max_size(budget.size)
        .runtime(deadpool::Runtime::Tokio1)
        .wait_timeout(Some(wait))
        .create_timeout(Some(wait))
        .recycle_timeout(Some(wait))
        .build()?;
    let weak = pool.weak();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(IDLE_LIFETIME).await;
            let Some(pool) = weak.upgrade().filter(|pool| !pool.is_closed()) else {
                break;
            };
            drop(pool.retain(|session, _| {
                session.idle_time() <= IDLE_LIFETIME
                    && session.created.elapsed() <= SESSION_LIFETIME
            }));
        }
    });
    Ok(pool)
}

impl fmt::Debug for GuestManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuestManager").finish_non_exhaustive()
    }
}

/// Close one idle guest session. Its socket task releases the budget place.
fn close_one_idle(pool: &GuestPool) -> bool {
    let mut removed = false;
    let idle = pool.retain(|_, _| {
        let keep = removed;
        removed = true;
        keep
    });
    !idle.removed.is_empty()
}

impl GuestManager {
    async fn configure(
        &self,
        client: Client,
        mut io: Connection<Socket, <MakeRustlsConnect as MakeTlsConnect<Socket>>::Stream>,
        place: GuestPlace,
    ) -> Result<GuestSession, tokio_postgres::Error> {
        let task = tokio::spawn(async move {
            let _place = place;
            // Notices and notifications can include row and parameter values.
            while let Some(Ok(_)) = std::future::poll_fn(|context| io.poll_message(context)).await {
            }
        });
        let mut session = GuestSession {
            client: ClientWrapper::new(client, task),
            statements: LinkedHashMap::new(),
            cache_capacity: self.login.cache_capacity,
            owner: None,
            type_queries: [false; 3],
            created: Instant::now(),
            returned: None,
            drain: Arc::clone(&self.drain),
            retiring: self.retiring.clone(),
            budget: Arc::clone(&self.budget),
        };
        async {
            let statement = session
                .prepare(
                    "SELECT set_config('statement_timeout', $1, false)",
                    &[Type::TEXT],
                )
                .await?;
            session
                .client
                .execute(&statement, &[&self.statement_timeout])
                .await?;
            Ok::<_, tokio_postgres::Error>(())
        }
        .instrument(tracing::info_span!("wamn.postgres.configure_connection"))
        .await?;
        Ok(session)
    }
}

impl Manager for GuestManager {
    type Type = Box<GuestSession>;
    type Error = anyhow::Error;

    fn create(&self) -> impl Future<Output = Result<Self::Type, Self::Error>> + Send {
        // Keep TLS setup state out of the future for a reused pool session.
        Box::pin(async move {
            let mut backoff = Duration::from_millis(10);
            loop {
                let place = self.budget.reserve_guest()?;
                // Read the TLS files on each attempt so new connections see renewed certificates.
                let tls = self.login.tls().await?;
                match self.config.connect(tls).await {
                    Ok((client, io)) => {
                        if let Ok(session) = self.configure(client, io, place).await {
                            return Ok(Box::new(session));
                        }
                    }
                    Err(error) if transient_connect_error(&error) => {}
                    Err(error) => return Err(error.into()),
                }
                // The pool applies the checkout deadline to all connection attempts.
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(self.wait / 5);
            }
        })
    }

    async fn recycle(&self, session: &mut Self::Type, _: &Metrics) -> RecycleResult<Self::Error> {
        if self.drain.deadline.get().is_some() || *self.retiring.borrow() {
            return Err(RecycleError::message("guest pool is draining"));
        }
        if session.created.elapsed() > SESSION_LIFETIME {
            return Err(RecycleError::message("guest session reached its lifetime"));
        }
        if session.idle_time() > self.ping_idle_time {
            session
                .client
                .batch_execute("")
                .instrument(tracing::info_span!("wamn.postgres.ping"))
                .await
                .map_err(|error| RecycleError::Backend(error.into()))?;
        }
        Ok(())
    }
}

fn transient_connect_error(error: &tokio_postgres::Error) -> bool {
    error
        .code()
        .is_some_and(|code| matches!(code.code(), "53300" | "57P03"))
        || error
            .source()
            .and_then(<dyn std::error::Error>::downcast_ref::<std::io::Error>)
            .is_some_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
}

/// The client and the statements that belong to its PostgreSQL session.
pub struct GuestSession {
    client: ClientWrapper,
    statements: LinkedHashMap<String, Statement>,
    cache_capacity: usize,
    owner: Option<(String, String)>,
    // tokio-postgres retains up to three of its own type lookup statements.
    type_queries: [bool; 3],
    created: Instant,
    returned: Option<Instant>,
    drain: Arc<PoolDrain>,
    retiring: watch::Receiver<bool>,
    budget: Arc<LoginBudget>,
}

impl fmt::Debug for GuestSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuestSession").finish_non_exhaustive()
    }
}

impl GuestSession {
    fn idle_time(&self) -> Duration {
        self.returned
            .map_or(Duration::ZERO, |returned| returned.elapsed())
    }

    /// The driver client for executing a statement on this session.
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// The search path of the transaction that owns the prepared statements.
    pub fn search_path(&self) -> Option<&str> {
        self.owner.as_ref().map(|(_, path)| path.as_str())
    }

    /// Get a cached statement or prepare it for this session.
    pub async fn prepare(
        &mut self,
        sql: &str,
        types: &[Type],
    ) -> Result<Statement, tokio_postgres::Error> {
        if let Some(statement) = self.statements.to_back(sql) {
            return Ok(statement.clone());
        }
        let statement = self.client.prepare_typed(sql, types).await?;
        for type_ in statement.params().iter().chain(
            statement
                .columns()
                .iter()
                .map(tokio_postgres::Column::type_),
        ) {
            self.count_type_queries(type_);
        }
        if self.cache_capacity > 0 {
            if self.statements.len() == self.cache_capacity {
                drop(self.statements.pop_front());
                // Flush the driver's protocol closes before returning the prepared plan.
                self.client.batch_execute("").await?;
            }
            self.statements.insert(sql.to_owned(), statement.clone());
        }
        Ok(statement)
    }

    fn count_type_queries(&mut self, type_: &Type) {
        use tokio_postgres::types::Kind;
        if Type::from_oid(type_.oid()).is_some() {
            return;
        }
        self.type_queries[0] = true;
        match type_.kind() {
            Kind::Enum(_) => self.type_queries[1] = true,
            Kind::Composite(fields) => {
                self.type_queries[2] = true;
                for field in fields {
                    self.count_type_queries(field.type_());
                }
            }
            Kind::Array(element)
            | Kind::Domain(element)
            | Kind::Range(element)
            | Kind::Multirange(element) => {
                self.count_type_queries(element);
            }
            _ => {}
        }
    }

    /// Number of protocol statements the host expects PostgreSQL to retain.
    pub fn cached_statements_size(&self) -> usize {
        self.statements.len() + self.type_queries.iter().filter(|&&present| present).count()
    }

    pub(super) async fn set_statement_owner(
        &mut self,
        app: &str,
        search_path: &str,
    ) -> Result<(), tokio_postgres::Error> {
        if self
            .owner
            .as_ref()
            .is_some_and(|(owner, path)| owner == app && path == search_path)
        {
            return Ok(());
        }
        self.owner = Some((app.to_owned(), search_path.to_owned()));
        if !self.statements.is_empty() {
            async {
                self.statements.clear();
                self.client.clear_type_cache();
                // Dropping the statement handles queues protocol closes before this request.
                self.client.batch_execute("").await
            }
            .instrument(tracing::info_span!("wamn.postgres.clear_statement_cache"))
            .await?;
        }
        Ok(())
    }
}

/// Owns a guest checkout until the host finishes or discards it.
#[derive(Debug)]
pub struct GuestConnection(Option<Object<GuestManager>>);

impl GuestConnection {
    async fn acquire(pool: &GuestPool) -> anyhow::Result<Self> {
        use deadpool::managed::PoolError;
        match pool.get().await {
            Ok(object) => Ok(Self(Some(object))),
            Err(PoolError::Backend(error)) => Err(error),
            Err(error) => Err(anyhow::anyhow!("{error}")),
        }
    }

    /// Borrow the session while preserving ownership in case the operation is dropped.
    pub fn connection(&mut self) -> &mut GuestSession {
        self.0.as_deref_mut().expect("guest checkout has a session")
    }

    /// Return a settled session to its pool. A draining or retired pool closes it instead.
    pub fn repool(mut self) {
        if let Some(object) = &mut self.0
            && object.drain.deadline.get().is_none()
            && !*object.retiring.borrow()
        {
            object.returned = Some(Instant::now());
            let budget = Arc::clone(&object.budget);
            drop(self.0.take());
            budget.released.notify_waiters();
        }
    }
}

impl Drop for GuestConnection {
    fn drop(&mut self) {
        if let Some(object) = self.0.take() {
            // Dropping ClientWrapper aborts the I/O task and closes the socket.
            drop(Object::take(object));
        }
    }
}
