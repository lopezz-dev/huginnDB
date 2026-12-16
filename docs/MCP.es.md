# Conector MCP de HuginnDB

> Nota: este archivo es la traducción al español de `MCP.md`. Si ves algo
> desactualizado respecto al original en inglés, ese es el que manda.

`huginndb-mcp` es un servidor headless de [Model Context Protocol](https://modelcontextprotocol.io)
que expone las bases de datos que HuginnDB ya conoce — los perfiles de
`profiles.json`, con las contraseñas leídas del llavero del sistema — a un
cliente MCP como Claude Code, Claude Desktop, Cursor, Antigravity o Codex. El
asistente puede entonces inspeccionar el estado *real* de tus bases de datos
(esquema, filas de ejemplo, recuentos de filas, versión del servidor,
privilegios) en lugar de adivinar.

Al ser un servidor MCP estándar sobre stdio sin código específico por
cliente, **cualquier** cliente MCP compatible con la especificación puede
usarlo — las secciones de abajo cubren los que tienen particularidades de
configuración que merece la pena documentar; cualquier otro que hable MCP (el
agente integrado de un editor, un harness a medida, …) funciona igual en
cuanto le indiques la ruta al binario.

Es un proceso **separado**. Por defecto abre sus propios *pools* de forma
perezosa, bajo demanda, y solo para las conexiones que expongas explícitamente:
no comparte los de la app de escritorio en ejecución. *Puede* compartirlos si
activas **Ajustes → Conexiones → Compartir pools con el conector MCP**, lo que
da a toda la máquina un único presupuesto de conexiones por servidor; ver
[Compartir los pools de la app](#compartir-los-pools-de-la-app). Cada conexión
expuesta tiene un **nivel de escritura** — `read-only` (por defecto), `data` o
`full` — configurado por conexión en **Ajustes → MCP**; las lecturas siempre
funcionan, y las escrituras solo se ejecutan si el nivel de esa conexión lo
permite. Ver [Seguridad](#seguridad).

Consulta [`MCP_CONNECTOR_ROADMAP.md`](MCP_CONNECTOR_ROADMAP.md) para el
razonamiento de diseño (en inglés).

## Primeros pasos

Cuatro pasos, una sola vez. Nada de esto necesita una terminal salvo que
quieras usarla.

**1. Instala HuginnDB.** El conector viaja dentro del instalador como binario
sidecar — no hay nada más que descargar ni nada que compilar.

**2. Elige a qué puede llegar el asistente.** Abre **Ajustes → MCP** y marca
las conexiones que quieras que vea. **Nada es alcanzable hasta que lo marcas**,
y esa es toda la decisión de acceso: la configuración del cliente de IA no
nombra ninguna conexión.

**3. Elige qué puede hacer.** Cada conexión marcada tiene un nivel de escritura
en el mismo panel:

| Nivel | Qué permite |
| --- | --- |
| `read-only` *(por defecto)* | Solo lecturas. Toda herramienta de escritura se rechaza. |
| `data` | Añade `INSERT` / `UPDATE` / `DELETE`. Sin cambios de esquema. |
| `full` | Añade `CREATE` / `DROP` / `ALTER`, vistas e índices. |

Déjalo todo en `read-only` hasta que tengas un motivo para no hacerlo. Tanto
esto como el paso 2 se releen en **cada llamada**, así que puedes cambiar de
opinión después sin reiniciar nada. Lo mismo vale para la propia conexión: si
la editas en HuginnDB (otra base de datos, host o usuario), la siguiente
llamada del conector usa los datos nuevos. Si esa conexión está abierta en la
app con el *bridge* activado, el conector te pide que la reconectes allí
primero, en vez de cerrarla por debajo de tus pestañas.

**4. Apunta tu cliente al conector.**

- **Claude Code** — pulsa **Añadir a Claude Code** en Ajustes → MCP. Ese es
  todo el paso. (Ejecuta `claude mcp add` por ti; ver
  [Claude Code (CLI)](#claude-code-cli) para hacerlo a mano.)
- **Claude Desktop** — descarga el `.mcpb` del
  [último release](https://github.com/lopezz-dev/huginnDB/releases) y suéltalo en
  **Ajustes → Extensiones**. Ver
  [Claude Desktop (extensión de un clic)](#claude-desktop-extensión-de-un-clic).
- **Cualquier otro** — copia el snippet JSON de Ajustes → MCP a la
  configuración de tu cliente. Lleva una ruta y nada más, así que es el mismo
  en cualquier máquina y se pega una sola vez.

**Comprueba que funciona.** Pídele al asistente: *"con huginndb, lista mis
conexiones, luego lista las tablas de \<nombre\> y enséñame 5 filas de la
primera."* Si responde con nombres de tabla reales, ya está.

### Si vienes de una configuración anterior a la 1.21

Tu configuración actual sigue funcionando exactamente igual — no hay que hacer
nada. Pero conviene saber qué cambió, porque la forma antigua ya no es la
buena.

Las conexiones expuestas vivían en la configuración del propio cliente como
`--connections <uuid>,<uuid>`, y por eso añadir una conexión obligaba a editar
ese fichero (uno por cliente) y reiniciarlo. Esa lista ahora vive en la app, en
el paso 2 de arriba.

**Un cliente lanzado con `--connections` queda fijado a esa lista** e ignora
las casillas, a propósito: un argumento que escribiste tú manda sobre una
casilla, en los dos sentidos. Para pasar un cliente a las casillas, quita el
flag de su configuración — el comando se queda en una ruta pelada — y marca lo
que quieras en Ajustes → MCP. Para dejar un cliente deliberadamente más
estrecho que el resto, deja el flag; ver [Fijar un cliente a un conjunto
concreto](#fijar-un-cliente-a-un-conjunto-concreto).

Un cambio de comportamiento que conviene conocer: `run_query` ya no acepta
sentencias que escriban. Esas van por `run_write`, y el rechazo lo dice.

## Obtener el binario

**Instalaciones empaquetadas (el caso normal):** `huginndb-mcp` se distribuye
como *sidecar* de Tauri, instalado justo al lado del ejecutable principal —
nada que compilar. Abre **Ajustes → MCP** en la app: muestra la ruta
resuelta, te deja elegir qué conexiones guardadas exponer, y genera
configuración lista para pegar en Claude Code / Claude Desktop / otros
clientes. El resto de este documento es la referencia de lo que ofrece ese
panel, más los clientes para los que no genera una plantilla (Codex).

**AppImage en Linux.** Un AppImage se ejecuta desde un montaje temporal
(`/tmp/.mount_Huginn…`) que cambia de nombre en cada arranque y se elimina al
cerrar la app, así que el *sidecar* que lleva dentro no tiene una ruta que un
cliente pueda guardar. Desde un AppImage, Ajustes → MCP da por eso el propio
archivo `.AppImage` más el argumento `--mcp`, que arranca el conector dentro
de la imagen:

```bash
claude mcp add huginndb -s user -- /ruta/a/HuginnDB.AppImage --mcp
```

```json
{ "mcpServers": { "huginndb": { "command": "/ruta/a/HuginnDB.AppImage", "args": ["--mcp"] } } }
```

Esa ruta sobrevive a reinicios y a las actualizaciones desde la app (que
sustituyen el archivo en su sitio). Mover o renombrar el `.AppImage` la rompe,
como a cualquier ruta; Ajustes → MCP muestra entonces el registro como
desfasado y ofrece **Actualizar registro** (ver [Claude Code](#claude-code-cli)).
Cualquier otro argumento que
pases (`--connections`, `--read-only`, …) va detrás de `--mcp`.

**Mantenerse al día sin abrir la app.** En Windows, HuginnDB instala las
versiones nuevas en segundo plano: una tarea programada comprueba al iniciar
sesión y otra una vez al día, e instala sin avisar con el mismo feed firmado
que usa la app. El conector se actualiza con ella, incluido el de la extensión
de Claude Desktop, que cede sus sesiones a esta copia. Espera mientras HuginnDB
está abierto, y la comprobación diaria también espera mientras un cliente de IA
tiene el conector en marcha; la de inicio de sesión instala igualmente, así que
si un cliente pierde el conector después, reinícialo. En Ajustes → Acerca de →
**Actualizaciones en segundo plano** se desactiva y se ve qué mecanismo está
funcionando en el equipo; si el administrador del dominio prohíbe las tareas
programadas, recurre a una entrada de inicio, y si también la prohíbe, lo dice
y deja las actualizaciones al botón de la app. Si una actualización lleva más
de un día esperando, las instrucciones del conector lo dicen y la herramienta de
IA lo transmite; el conector lo sabe por lo que registró la app y nunca
consulta el feed de actualizaciones por su cuenta. `huginndb.exe --update` hace
la misma comprobación a mano.

**Compilar desde el código fuente (solo desarrollo):** el conector vive en su
propio crate del workspace (`src-tauri/mcp-server/`), fuera del `Cargo.toml`
de la app de escritorio para que un `pnpm tauri:build` normal nunca lo
compile ni lo empaquete por su cuenta (ver el gotcha del `[[bin]]` múltiple
de tauri-bundler en `CLAUDE.md` para el porqué; el workflow de release lo
prepara aparte como sidecar). Compílalo explícitamente:

```bash
cd src-tauri
cargo build --release -p huginndb-mcp
# binario en: src-tauri/target/release/huginndb-mcp[.exe]
```

## Configurar un cliente

Cada cliente apunta a la **ruta absoluta** del conector — consíguela en
Ajustes → MCP en una instalación empaquetada, o mira [Obtener el
binario](#obtener-el-binario) para una compilación desde fuente (en Windows,
`…\target\release\huginndb-mcp.exe`).

**A qué conexiones puede llegar se elige en la app**, no en la configuración
del cliente: abre **Ajustes → MCP** y márcalas. El conector relee esa elección
de `profiles.json` en cada llamada, así que exponer una conexión más es marcar
una casilla — sin editar configuración ni reiniciar el cliente. Nada queda
expuesto hasta que lo marcas.

Por eso ninguna de las plantillas de abajo lleva un id de conexión: son las
mismas en cualquier máquina y se pegan una sola vez. (Antes de 1.21 el conjunto
expuesto vivía aquí como `--connections <uuid>,<uuid>`; esas configuraciones
siguen funcionando — ver [Fijar un cliente a un conjunto
concreto](#fijar-un-cliente-a-un-conjunto-concreto).)

**Cómo nombrar una conexión en un prompt.** Cada herramienta acepta el
**nombre** de la conexión tal y como aparece en HuginnDB — *"con huginndb, lista
las tablas de Producción MySQL"* — o su id de perfil. `list_connections`
devuelve ambos. Los nombres se comparan sin distinguir mayúsculas; si dos
conexiones expuestas comparten uno, el conector lo dice y pide el id en vez de
adivinar.

### Claude Code (CLI)

**Ajustes → MCP tiene un botón "Añadir a Claude Code"** que ejecuta esto
mismo por ti, si el CLI `claude` está en tu `PATH`. Pulsarlo dos veces es
inofensivo — informa de que ya estaba registrado en vez de fallar. Para
deshacerlo, `claude mcp remove huginndb`.

El panel también lee qué tiene registrado Claude Code como `huginndb` (de
`~/.claude.json`, o `$CLAUDE_CONFIG_DIR/.claude.json`; nunca ejecuta el CLI
solo para mirar). Cuando ese registro es este conector pero con un comando que
esta instalación ya no usa (un AppImage registrado por una versión anterior, que
apuntaba a un montaje temporal, o una instalación que se movió), lo dice y
ofrece **Actualizar registro**. Eso ejecuta `claude mcp remove huginndb -s
user` y después el `add` de arriba, conservando los argumentos que hubieras
añadido (`--connections`, `--read-only`, …); si el `add` falla, se restaura
la entrada anterior. Otro servidor que casualmente se llame `huginndb` se
muestra y se deja como está.

Lo mismo a mano:

```bash
claude mcp add huginndb -s user -- /ruta/absoluta/a/huginndb-mcp
```

- El `--` separa el comando+args del servidor de los flags propios de
  `claude`.
- `-s user` lo deja disponible en todos los proyectos; usa `-s local` (el
  valor por defecto) solo para el repo actual.
- Compruébalo con `/mcp` dentro de una sesión, y luego prueba *"con huginndb,
  lista las tablas de `<nombre>` y muéstrame 5 filas de la primera"*.

Configuración equivalente escrita a mano (`~/.claude.json`, o un `.mcp.json`
de proyecto):

```json
{
  "mcpServers": {
    "huginndb": {
      "command": "/ruta/absoluta/a/huginndb-mcp",
      "args": []
    }
  }
}
```

### Claude Desktop (extensión de un clic)

Cada release adjunta un **MCP Bundle** — `huginndb-mcp-<versión>-win32.mcpb`
(y uno `-linux`) en la
[página de releases](https://github.com/lopezz-dev/huginnDB/releases).
Descárgalo y abre **Ajustes → Extensiones** en Claude Desktop: arrastra el
fichero o usa *Instalar extensión*. Ni ruta que copiar ni JSON que editar.

El bundle lleva su propia copia del conector, pero no es autónomo:
**HuginnDB tiene que estar instalado en la misma máquina**, porque ahí es donde
viven los perfiles de conexión y sus entradas del llavero. Qué conexiones puede
alcanzar sigue siendo Ajustes → MCP en la app, y se sigue releyendo en cada
llamada — la extensión no tiene ajustes propios, que es justo la gracia.

**La extensión se instala una vez; las actualizaciones llegan con la app.** En
Windows, la copia del bundle cede la sesión al conector instalado junto a
`huginndb.exe` (lo localiza por la clave de desinstalación del instalador y, si
no, en `%LOCALAPPDATA%\HuginnDB\`), así que actualizar HuginnDB actualiza lo que
ejecuta Claude Desktop, incluida la política gestionada que ese conector aplica.
La copia propia del bundle solo sirve la sesión cuando no encuentra una
instalada. `HUGINNDB_MCP_PATH` apunta a otra copia instalada o, definida pero
vacía, desactiva el traspaso.

Usa la vía manual de abajo si quieres fijar un cliente a un subconjunto con
`--connections`, que el bundle no pasa.

### Claude Desktop (manual)

Ajustes → Developer → **Edit Config** abre `claude_desktop_config.json`
(`%APPDATA%\Claude\` en Windows, `~/Library/Application Support/Claude/` en
macOS). Añade el servidor y **reinicia la app**:

```json
{
  "mcpServers": {
    "huginndb": {
      "command": "C:\\ruta\\a\\huginndb-mcp.exe",
      "args": []
    }
  }
}
```

En Windows, duplica las barras invertidas en la ruta JSON (`\\`).

### Cursor

Cursor lee los servidores MCP de un `mcp.json` con la misma forma
`mcpServers` que Claude Desktop — bien `.cursor/mcp.json` en la raíz de un
proyecto (limitado a ese proyecto) o `~/.cursor/mcp.json` (global, todos los
proyectos):

```json
{
  "mcpServers": {
    "huginndb": {
      "command": "/ruta/absoluta/a/huginndb-mcp",
      "args": []
    }
  }
}
```

También puedes añadirlo desde la UI de Ajustes → MCP de Cursor ("Add new
global MCP server") si prefieres no editar el archivo a mano. De cualquier
forma, el snippet JSON que genera Ajustes → MCP en la app se pega tal cual.

### Antigravity (Google)

Antigravity — el IDE agéntico de Google potenciado por Gemini — usa la misma
forma `mcpServers`/`command`/`args`. En vez de buscar el archivo de
configuración (su ubicación ha cambiado entre versiones de Antigravity),
añade el servidor desde la UI: **panel del Agente → menú "…" → MCP Servers →
Manage MCP Servers → View raw config**, y pega:

```json
{
  "mcpServers": {
    "huginndb": {
      "command": "/ruta/absoluta/a/huginndb-mcp",
      "args": []
    }
  }
}
```

Guarda y pulsa refrescar en la lista de Installed MCP Servers. (La única
diferencia real de Antigravity frente a Cursor/Claude Desktop está en los
servidores remotos por HTTP, que usan `serverUrl` en vez de
`command`/`args` — no aplica aquí, ya que `huginndb-mcp` es un proceso local
sobre stdio.)

### Codex CLI

Codex lee los servidores MCP de `~/.codex/config.toml` (TOML, no el JSON de
Claude). Añade una tabla `[mcp_servers.<nombre>]`:

```toml
[mcp_servers.huginndb]
command = "C:\\ruta\\a\\huginndb-mcp.exe"
args = []
# opcional: startup_timeout_sec = 20
```

O añádelo desde la CLI (los servidores stdio toman un comando separado por
`--`):

```bash
codex mcp add huginndb -- /ruta/absoluta/a/huginndb-mcp
```

Las herramientas aparecen entonces bajo el servidor `huginndb` dentro de
Codex.

## Flags de línea de comandos

| Flag | Por defecto | Significado |
| --- | --- | --- |
| `--connections <a,b,c>` | *(ninguna)* | Fija este cliente exactamente a estos IDs de perfil, ignorando las casillas de Ajustes → MCP. Sin el flag, el servidor se remite a esas casillas y las relee en cada llamada, que es el montaje normal. `--connections ""` fija un conjunto vacío — un "no expongas nada" explícito. |
| `--max-rows <n>` | *(ninguno)* | Sustituye el límite de filas **por defecto** (Ajustes → MCP → *Filas por llamada*, 200) solo para este cliente. Una conexión con límite propio lo conserva. Véase [Límite de filas](#límite-de-filas). |
| `--read-timeout-secs <n>` | `180` | Tiempo que pueden tardar en total las lecturas de una llamada, bajo el timeout MCP de la conexión. Ponlo por debajo del límite de tu cliente; no puede pasar de 300. Véase [Lecturas](#lecturas-el-mismo-timeout-y-un-cliente-que-se-rinde-las-para). |
| `--read-only[=true\|false]` | `false` | Kill-switch global: fuerza **todas** las conexiones a solo lectura sin importar su nivel de escritura guardado. Una forma rápida de exponer el conector en modo garantizado-seguro sin tocar ningún perfil. |
| `--allow-writes` | — | **Obsoleto e ignorado.** Las escrituras ahora se gobiernan por conexión mediante el nivel de escritura configurado en Ajustes → MCP (ver [Seguridad](#seguridad)); este flag ya no concede nada y solo imprime un aviso de obsolescencia. |

Los flags aceptan tanto `--flag valor` como `--flag=valor`.

### Fijar un cliente a un conjunto concreto

`--connections id1,id2` sobreescribe las casillas de Ajustes → MCP solo para ese
cliente, durante toda la vida del proceso. Úsalo cuando un cliente deba ver un
conjunto más estrecho que el resto — un agente de pruebas limitado a una base de
staging, por ejemplo — o para que una configuración anterior a 1.21 siga
funcionando sin tocarla.

La fijación es absoluta en ambos sentidos: marcar una conexión en la app no
amplía un cliente fijado, y desmarcarla no lo estrecha. Un argumento que
escribió el usuario manda sobre una casilla, así que la única forma de cambiar
lo que ve un cliente fijado es editar su configuración y reiniciarlo — que es
justo la fricción que las casillas existen para quitar, así que prefiérelas
salvo que quieras expresamente un cliente con un conjunto distinto.

El id de un perfil está en Ajustes → MCP, o en `profiles.json` dentro del
directorio de configuración de tu plataforma (`%APPDATA%\HuginnDB` en Windows,
`~/.config/HuginnDB` en Linux, `~/Library/Application Support/HuginnDB` en
macOS) — es el campo `id`, no el `name` visible.

## Huella de conexiones

El conector es un proceso **separado** de la app de escritorio de HuginnDB, con
sus propios pools de conexiones. No comparte los de la app. Eso tiene una
consecuencia que conviene conocer antes de apuntarlo a una base de datos que
también usa otra gente:

- Cada cliente MCP que tenga `huginndb-mcp` configurado lanza **su propia
  copia**. Claude Code y Claude Desktop configurados contra el mismo perfil son
  dos procesos, cada uno con su pool.
- Esos pools se suman a los de la app de escritorio, a los del origen de datos de
  tu IDE y a los de cualquier backend que apunte al mismo servidor. Todos cuentan
  contra el mismo `max_connections` del servidor.

Dos valores por defecto lo mantienen acotado:

- **`--max-connections` vale `2`** por conexión expuesta, en lugar del `5` de la
  app de escritorio. MCP es petición/respuesta sobre stdio y las herramientas se
  despachan de una en una, así que un pool mayor no compra nada aquí. Es además
  un presupuesto *por servidor* dentro de este proceso: dos conexiones expuestas
  que apunten al mismo host lo comparten en lugar de tener una cada una.
- **Los pools inactivos se cierran a los 5 minutos** sin llamadas. El conector es
  de vida larga pero su trabajo va a ráfagas; un pool abierto para una pregunta no
  se mantiene el resto de la semana. Se reabre de forma transparente en la
  siguiente llamada.

### Compartir los pools de la app

Si la app de escritorio está en ejecución, puede atender las consultas del
conector con *sus propios* pools — activa **Ajustes → Conexiones → Compartir
pools con el conector MCP**. Entonces:

- Toda la máquina tiene un único presupuesto por servidor. La app es dueña de
  todas las conexiones; el conector (y cualquier otro conector, uno por cliente
  MCP) no abre ninguna.
- La actividad del conector aparece en la **Consola** de la app en directo — cada
  exploración, consulta y escritura, en el momento — en lugar de solo en
  `mcp-audit.log` a posteriori. Las escrituras se siguen auditando en ese fichero
  igualmente.
- El nivel de escritura lo vuelve a comprobar la app, de forma independiente a la
  comprobación del propio conector.

Está **desactivado por defecto**, porque abre un listener (solo loopback y
protegido por token) que da frente a todas las bases de datos que tengas
guardadas. Cuando la app no está en ejecución —o el ajuste está apagado— el
conector abre sus propios pools exactamente como se describe arriba, y lo indica
por stderr si pierde la app a mitad de sesión.

Si un servidor sigue justo, fija un techo por conexión en HuginnDB (Ajustes →
Conexiones, o el campo **Máximo de conexiones** de la propia conexión). Se guarda
en `profiles.json`, que este conector lee, así que se aplica al sidecar sin
configuración adicional. Ajustes → Conexiones muestra además cuántos pools
mantiene la app de escritorio ahora mismo, y permite liberar los de cada base de
datos a demanda.

## Herramientas

| Herramienta | Qué hace |
| --- | --- |
| `list_connections` | Qué bases de datos puede alcanzar este servidor, con la política de escritura de cada una, su límite de filas y, si una política gestionada los recorta, `policy_limits` (véase [más abajo](#lo-que-permite-la-política-gestionada-dicho-de-antemano)). |
| `list_databases` | Bases de datos / esquemas / catálogos de una conexión. |
| `list_tables` | Tablas y vistas, con recuentos de filas y tamaños aproximados. |
| `describe_table` | Estructura completa: columnas, tipos, nulabilidad, PK, FKs, índices. Funciona también sobre una vista, y añade un objeto `view` con su definición cuando la relación lo es — `query` (el cuerpo del SELECT) en SQL, `viewOn` + `pipeline` en MongoDB. Si una política gestionada recorta lo que la IA puede hacer en la relación, añade `policy_limits` (`can`, `writable_columns`). |
| `list_indexes` | Índices de una tabla y las columnas que cubre cada uno. En MongoDB cada entrada lleva además un objeto `mongo` con la definición completa — dirección y tipo de cada clave, `sparse`, TTL, filtro parcial, colación, pesos, tamaño y uso. Léelo antes de recrear un índice: la lista de columnas por sí sola no distingue `{createdAt: -1}` de `{createdAt: 1}`. |
| `run_query` | Ejecuta una única sentencia de **solo lectura** (SQL para Postgres/MySQL/SQLite/SQL Server, estilo mongosh para MongoDB). Cualquier cosa que escriba se rechaza aquí diga lo que diga el nivel. |
| `run_write` *(escritura)* | Ejecuta una única sentencia que **cambia** la base de datos. El DML necesita `data`, el DDL `full`. Una lectura también se rechaza aquí — va en `run_query`, que no necesita permiso de escritura. |
| `run_queries` | Ejecuta varias sentencias **de solo lectura** en una llamada, cada una como lo haría `run_query`. La que falla se informa en su propio hueco y las demás se ejecutan igual. Las filas comparten un único presupuesto: el [límite de filas](#límite-de-filas) de la conexión. |
| `running_queries` | Las lecturas de IA en curso en una conexión, de cualquier cliente MCP y del panel de IA, de la más antigua a la más reciente: `query_id`, `state` (`queued` o `running`), `elapsed_ms` y el inicio del SQL. Nunca muestra otras sesiones del servidor. |
| `cancel_query` | Para una de esas lecturas por su `query_id`. Se cierra su sesión y se le pide al servidor que pare la sentencia; su propia llamada termina diciendo que se paró. Solo alcanza lecturas de IA de esa conexión, así que también funciona en conexiones de solo lectura. Responde `stopped` o `not_found`. |
| `run_writes` *(escritura)* | Aplica varias escrituras de fila (`INSERT`/`UPDATE`/`DELETE`) en **una transacción**: o entran todas o ninguna. Cada escritura puede llevar `expect_rows`; las lecturas de `verify` se ejecutan tras el commit y vuelven en la misma respuesta. Necesita `data` o `full`. Ver [Lotes](#lotes-menos-llamadas-menos-tokens). |
| `run_script` *(escritura)* | Ejecuta un script SQL entero — una migración, un fichero `.sql` — en **una única sesión fijada**, en orden, así que las tablas temporales y los `SET` duran hasta el final del script. SQL Server lo ejecuta lote `GO` a lote `GO`, así que una variable `DECLARE` vive lo que su lote, como en SSMS. Una transacción por defecto. Va en línea como `sql` o como `path` a un fichero local. Necesita `data`; cualquier DDL, tablas temporales incluidas, necesita `full`. No MongoDB. Ver [Scripts](#scripts-tablas-temporales-y-migraciones). |
| `browse_table` | Navega una página de filas sin escribir SQL. |
| `server_version` | El motor y la versión conectados. |
| `list_users` / `list_privileges` | Usuarios/roles del servidor y sus permisos. |
| `pulse_health` | Constantes vitales en vivo — consultas/s, presión de conexiones, tasa de aciertos de caché — normalizadas a un único catálogo de métricas sea cual sea el motor. Solo MySQL y MongoDB. |
| `pulse_metrics` | Histórico guardado de una métrica, leído del muestreador en disco de Pulse, de más antiguo a más reciente. Vacío salvo que la conexión tenga el muestreador de histórico de Pulse activado en Ajustes. |
| `pulse_top_queries` | Sentencias en las que el servidor ha invertido más tiempo, cada una con un `sample` ejecutable cuando hay uno disponible. |
| `pulse_explain` | Cómo ejecuta el servidor una sentencia de solo lectura — la tuya, o el `sample` de una fila de `pulse_top_queries`. Por defecto, el plan, sin ejecutarla. En MongoDB, pasa la sentencia sin `.explain()` (`run_query` rechaza esa forma y remite aquí); `verbosity: "executionStats"` la ejecuta e informa de lo que examinó cada etapa y cuánto tardó, acotado por el tiempo límite de operación de la conexión. MySQL devuelve solo el plan. SQL Server devuelve su plan **estimado**, resumido: coste de la sentencia, operadores en árbol con filas estimadas, los mayores recorridos con filas leídas y tamaño de la tabla, índices que faltan y avisos. Lo lee en una sesión que se cierra después y necesita el permiso `SHOWPLAN`. Los costes estimados no cuentan el trabajo por fila de funciones escalares como `DECOMPRESS`: pondéralo por las filas que lee un recorrido. Llámala antes de una lectura que pueda ser pesada: cuesta milisegundos. Rechaza cualquier cosa que no sea de solo lectura, una única sentencia, y que no sea ella misma `EXPLAIN`/`ANALYZE`. |
| `pulse_storage` | Las relaciones más grandes de la conexión, de mayor a menor, desglosadas en datos / índices / espacio libre. |
| `pulse_sessions` | Cada sesión u operación abierta ahora mismo en el servidor, con una cadena de bloqueo a mejor esfuerzo en MySQL. |
| `pulse_index_usage` | Uso de índices en las relaciones más grandes, de menos a más leído — la forma más rápida de detectar un índice que nadie lee. |
| `insert_row` *(escritura)* | Inserta una fila (valores como texto; valores por defecto de la BD para columnas omitidas). Requiere `data` o `full`. |
| `update_cell` *(escritura)* | Actualiza una columna de la única fila identificada por su clave primaria completa. Requiere `data` o `full`. |
| `delete_rows` *(escritura)* | Borra una o más filas, cada una identificada por su clave primaria completa. Requiere `data` o `full`. |
| `save_view` *(escritura)* | Crea una vista, redefine una existente o la renombra. Pasa solo `name` y `query` — la herramienta lee la definición actual para decidir cuál de las tres es. Con `preview: true` devuelve las sentencias sin ejecutarlas, y eso es una lectura. Requiere `full`. |
| `drop_view` *(escritura)* | Elimina una vista. Rechaza cualquier cosa que no lo sea. Requiere `full`. |
| `create_index` *(escritura)* | **Solo MongoDB.** Crea un índice. `keys` es texto fuente (`{createdAt: -1}`, `{location: "2dsphere"}`), más las opciones habituales — unique, sparse, hidden, TTL, filtro parcial, colación, pesos de texto y una vía de escape `extraOptions`. Requiere `full`. |
| `drop_index` *(escritura)* | **Solo MongoDB.** Elimina un índice por nombre. `_id_` se rechaza. Requiere `full`. |

`list_connections` informa del nivel de escritura efectivo de cada conexión,
para que el asistente sepa de antemano qué puede hacer.

Cada herramienta lleva además un **título** y **anotaciones** MCP:
`readOnlyHint` en las dieciocho que solo leen, y `destructiveHint` /
`idempotentHint` en las diez que escriben (`insert_row` y `create_index` se
marcan como aditivas, no destructivas). Los clientes las usan para decidir
cuánta fricción merece una llamada, así que un `list_tables` ya no parece tan
arriesgado como un `delete_rows`.

Leer y escribir son **dos herramientas** — `run_query` y `run_write` — en vez
de una que abarque ambas. Las reglas de permisos de un cliente se aplican por
nombre de herramienta, así que un ejecutor único hacía imposible expresar "los
SELECT que pasen, lo demás que me pregunte", y obligaba a que la anotación
describiera el más peligroso de los dos tiers. Separadas, ambas son constantes
honestas que ningún cambio de nivel puede dejar obsoletas: `run_query` es
`readOnlyHint`, `run_write` es `destructiveHint`. Cada una rechaza el tráfico
de la otra y dice qué herramienta usar en su lugar.

### Límite de filas

Todo resultado que recibe un asistente está acotado, para que una llamada no
vuelque una tabla entera en el contexto del modelo: `run_query`, `run_write`,
`browse_table`, y toda una lista de `run_queries` o de `verify` en conjunto. El
límite se resuelve en cada llamada, así que un cambio vale para la siguiente sin
reiniciar el cliente:

1. el límite propio de la conexión — el número junto a ella en **Ajustes → MCP**
   (vacío sigue el valor por defecto);
2. si no, `--max-rows`, si la línea de comandos del cliente lo lleva;
3. si no, el valor de **Ajustes → MCP → Límites → Filas por llamada**: **200**.

Se ajusta a 1–10 000, y el `mcpMaxRows` de una política gestionada (véase
`POLICY.es.md`) puede bajarlo pero nunca subirlo. `list_connections` informa del
límite de cada conexión como `max_rows`, para que el asistente dimensione una
consulta antes de lanzarla.

**Por qué 200 y no los 1000 de versiones anteriores.** El límite existe para que
un resultado quepa en el contexto del modelo, y 1000 no cabía: Claude Code
rechaza por defecto un resultado de herramienta MCP de más de 25 000 tokens, y
mil filas de una tabla corriente de diez columnas son varias veces eso — así que
el valor anterior producía un resultado que el cliente descartaba en vez de uno
más corto que el modelo pudiera usar. Doscientas filas así son unos
10 000–15 000 tokens. Súbelo en una conexión de filas estrechas y bájalo en una
con columnas JSON o de texto anchas.

**Qué dice un resultado recortado.** Además de `"truncated": true`, lleva el
límite y una frase que nombra el ajuste que lo fijó y qué hacer en su lugar:

```json
{"columns":[…],"rows":[…],"truncated":true,"row_limit":200,
 "notice":"Only the first 200 rows are shown: the MCP row limit is 200, set by the default limit in HuginnDB → Settings → MCP. Do not treat this as the complete result — aggregate (COUNT/GROUP BY), filter, or page with LIMIT/OFFSET (.skip()/.limit() on MongoDB)."}
```

`browse_table` pagina en vez de recortar: una página que acotó el límite lo dice
y da el `offset` de la siguiente. Un resultado que no se recortó no lleva ninguno
de los dos campos.

### Lo que permite la política gestionada, dicho de antemano

`write_policy` dice lo que permite el ajuste MCP de la propia conexión. Con una
política gestionada (véase `POLICY.es.md`), el rol de la IA puede permitir
menos: menos operaciones, ninguna consulta libre bajo una regla que nombra
bases o tablas, ni Pulse ni las herramientas de sesiones sin `monitor`, o solo
algunas columnas al escribir. Si nadie se lo dice, el modelo lo descubre
probando, y cada llamada rechazada es un turno que paga la persona. Por eso lo
dicen las dos herramientas a las que el modelo llama antes de actuar:

- **`list_connections`** añade `policy_limits` a las conexiones que la
  política recorta:
  - `can`: las operaciones que quedan al aplicar la política y `write_policy`,
    cuando son menos de las que permite `write_policy` sola. Es un tope para
    la base propia de la conexión, y una tabla concreta puede permitir menos.
  - `free_queries`: `"none"` cuando solo funcionan las herramientas de tabla
    (listar, describir, hojear y las escrituras de fila que permita la regla),
    o `"mongo_reads"` cuando una lectura de MongoDB sigue funcionando, juzgada
    por las colecciones que nombra.
  - `monitor: false`: se rechazan las herramientas de Pulse,
    `running_queries`, `list_users` y `list_privileges`.
- **`describe_table`** añade `policy_limits` para esa relación:
  - `can`: como arriba, para esta relación.
  - `writable_columns`: `insert` y `update`, las columnas a las que
    `insert_row` puede dar valor y las que `update_cell` puede cambiar, cuando
    no son todas.

```json
{"id":"…","name":"ERP","write_policy":"full","max_rows":200,
 "policy_limits":{"can":["select","insert"],"free_queries":"none","monitor":false}}
```

Si la política no recorta nada no se añade nada, así que un equipo sin
política no gasta tokens en esto. Los campos son orientativos: cada petición
se sigue comprobando por su cuenta, con la política de escritura y con la
gestionada, digan lo que digan. Cada respuesta sale de la misma comprobación
que juzga la petición; los verbos y las columnas de una relación se le
preguntan verbo a verbo y columna a columna. Nada nombra los patrones de una
regla, su lista `deny` ni una tabla que el rol oculta: las columnas escribibles
de una relación son sus propios nombres de columna, resueltos contra la
política.

### Lotes: menos llamadas, menos tokens

Cada llamada a una herramienta es un turno del modelo, y cada turno vuelve a
pagar toda la conversación hasta ese punto; en un plan de suscripción pesa más
el número de llamadas que lo que devuelve cada una. Un agente que cambia unas
cuantas filas de configuración con un `run_write` por fila, y luego relee cada
una para comprobar que se aplicó, gasta casi todo su presupuesto en idas y
vueltas. Dos herramientas hacen ese mismo trabajo con una llamada cada una:

- **`run_queries`** recibe una lista de lecturas y devuelve un resultado por
  lectura, en orden. Una lectura que falla vuelve como `{"error": "…"}` en su
  hueco sin parar las demás; una sentencia que escribe se rechaza en su hueco y
  no se ejecuta.
- **`run_writes`** recibe una lista de escrituras de fila y las ejecuta en
  **una transacción** sobre una sola sesión: o se aplican todas o ninguna, así
  que nunca queda una lista a medio aplicar que haya que ir a revisar.
  - `expect_rows` en una escritura indica cuántas filas debe tocar. Un `UPDATE`
    cuyo `WHERE` no encuentra nada (una clave mal escrita, el motivo habitual
    para releer) deshace todo el lote con un mensaje que dice qué escritura y
    cuántas filas tocó.
  - `verify` es una lista de lecturas que se ejecutan **después del commit** y
    vuelven en la misma respuesta, así que comprobar el resultado no cuesta una
    llamada más. Se ejecutan igual que con `run_query`, transacción de solo
    lectura incluida, y si una falla la respuesta nunca se convierte en error:
    las escrituras sí se aplicaron.
  - Se rechaza, con el motivo: más de 50 escrituras, una entrada con más de una
    sentencia, `BEGIN`/`COMMIT`/`SET`/`USE` y similares (la transacción la abre
    la herramienta), una lectura (va en `verify`), un cambio de esquema (MySQL
    hace commit alrededor de cada sentencia DDL, así que no podría ser atómico;
    usa `run_write`) y un `UPDATE`/`DELETE` sin predicado.
  - **MongoDB** ejecuta las escrituras en orden, sin transacción, y se para en
    el primer fallo; la respuesta dice `"atomic": false` y el error indica qué
    escrituras ya se habían aplicado. En **MySQL** la atomicidad es tan real
    como el motor de almacenamiento de la tabla: InnoDB la respeta, MyISAM no.

Una respuesta de `run_writes` tiene esta forma:

```json
{"atomic":true,"rows_affected":[1,1],"total_affected":2,"verify":[{"columns":[{"name":"v","data_type":"TEXT"}],"rows":[["on"]],"rows_affected":1,"elapsed_ms":0,"total":null,"truncated":false}]}
```

### Scripts: tablas temporales y migraciones

El resto de herramientas toma la sesión del pool que esté libre, así que el
estado de sesión no sobrevive de una llamada a la siguiente: una `CREATE
TEMPORARY TABLE` (o un `#staging` de T-SQL) creada por un `run_write` casi
nunca está — o está en otra sesión — cuando la siguiente llamada la busca, y un
`SET` se pierde igual. Por eso parecía que HuginnDB «no soporta tablas
temporales ni lotes», y un asistente reescribía la migración en sentencias
sueltas llenas de CTEs.

**`run_script`** ejecuta un script entero en **una sola sesión**, en orden, y
contesta en una respuesta:

- **El script**, como `sql` (sentencias separadas por `;`; una línea con solo
  `GO` también separa, así que los scripts de SQL Server corren tal cual se
  guardaron), o como `path` — la ruta absoluta de un fichero `.sql` local, que
  el conector lee él mismo para que una migración grande no pase nunca por la
  conversación. UTF-8, con o sin BOM, y UTF-16 con BOM (lo que guarda SQL
  Server Management Studio). Hasta 10 000 sentencias y 16 MB por llamada.
- **Una transacción por defecto**: `BEGIN` antes de la primera sentencia,
  `COMMIT` tras la última y rollback al primer fallo, con un error que nombra
  la sentencia y su línea. `BEGIN`/`COMMIT`/`SAVEPOINT`/`SET autocommit` dentro
  del script se rechazan en este modo. Con `"transaction": false` el script
  corre exactamente como está escrito — su propio control de transacciones
  incluido — y un fallo dice cuántas sentencias anteriores se ejecutaron y se
  quedan aplicadas.
- **En SQL Server la unidad es el lote `GO`**, como en SSMS y `sqlcmd`: cada
  lote va entero al servidor, así que las variables `DECLARE`, los `IF`/`WHILE`/
  `BEGIN … END` y `BEGIN TRY … END CATCH` funcionan dentro de él, y una variable
  no llega al lote siguiente. Lo que vive en la sesión — tablas `#temp`, `SET`,
  la transacción — sí cruza lotes. Las comprobaciones siguen leyendo cada
  sentencia: una sola sentencia DDL en cualquier punto de un lote (un `EXEC`
  incluido, aunque no lleve `;` delante o esté dentro de un `IF`) hace que el
  script necesite `full`. En modo transacción el script corre con
  `XACT_ABORT ON`, así que un `THROW` o cualquier error lo deshace todo; un
  `COMMIT`/`ROLLBACK` dentro de un `IF` o un `CATCH` se rechaza igual que uno
  suelto. Un lote de varias sentencias devuelve sus resultados pero no sus
  recuentos de filas (el protocolo de lote simple no los trae): se cuenta en
  `uncounted_batches` y queda fuera de `total_affected`. Un fallo nombra el
  lote y la línea que da SQL Server, con la numeración del propio script.
- **En MySQL**, un cambio de esquema persistente (y `LOCK TABLES`) hace commit
  implícito, lo que partiría la transacción, así que en modo transacción se
  rechaza indicando `"transaction": false`. `CREATE/DROP TEMPORARY TABLE` no
  hace commit en MySQL y vale en los dos modos.
- **Resultados**: cada `SELECT` del script devuelve sus filas (todas comparten
  un único presupuesto: el límite de filas de la conexión; un resultado
  recortado lleva `row_limit` y un `notice`), marcadas con el índice de la sentencia
  y su línea; las escrituras se suman en `total_affected`. Los recuentos por
  sentencia se omiten: en una migración son miles de números que nadie lee.
- **La sesión se cierra al terminar**, nunca vuelve al pool, así que las tablas
  temporales, los `SET`, un `USE` o una transacción que el script dejara
  abierta no se cuelan en la siguiente llamada ni en la rejilla de la app.

El nivel es el del script: las escrituras de fila necesitan `data` y
**cualquier DDL necesita `full`, tablas temporales incluidas**. Es una decisión
(ADR #121), no un olvido: una tabla temporal no cambia el esquema persistente,
pero la política sigue siendo una lectura literal de la sentencia y una
conexión en `data` sigue significando «solo filas». Un script que solo lee se
rechaza — `run_queries` ejecuta esas lecturas en la transacción de solo lectura
que recibe toda lectura de la IA. Los comentarios ejecutables (`/*!40101 … */`,
habituales en la salida de `mysqldump`) se comprueban tal como los ejecuta
MySQL. `DELIMITER` es un comando del cliente `mysql`, no SQL, y se rechaza: una
rutina cuyo cuerpo lleva `;` va por `run_write`. **MongoDB** se rechaza — no
tiene objetos de sesión que fijar; `run_writes` ejecuta en orden una lista de
escrituras de MongoDB.

```json
{"transaction":true,"statements":6,"total_affected":8,"results":[{"statement":4,"line":5,"columns":[{"name":"n","data_type":"INTEGER"}],"rows":[[3]],"rows_affected":1,"elapsed_ms":0,"total":null,"truncated":false}]}
```

### Scripts largos: el timeout y qué pasa cuando vence

`run_script` y `run_writes` corren como mucho **300 segundos**, salvo que lo
digan las dos partes:

- **la llamada** pide más con `timeout_seconds`;
- **la conexión** lo permite. Su techo es el segundo número que tiene al lado en
  HuginnDB → Ajustes → MCP, en segundos (vacío es 300, y el máximo es un día).
  Es local, como la política de escritura: un origen compartido nunca lo sube
  ni lo baja.

La llamada recibe el menor de los dos. Subir solo el techo no alarga nada, así
que súbelo únicamente en las copias de trabajo donde una carga pueda tardar
horas.

Cuando se acaba el tiempo, HuginnDB **cancela la sentencia en el servidor**,
deshace la transacción y devuelve un error que nombra la sentencia, el timeout
aplicado y qué ha pasado con el trabajo:

| Situación | Qué dice el error | ¿Seguro? |
| --- | --- | --- |
| SQL Server, en la transacción propia de `run_script` (por defecto) o en `run_writes` | No se confirmó nada: o el servidor reconoció la cancelación (un Attention de TDS) y el rollback dejó `@@TRANCOUNT` en 0, o se cerró la sesión, con lo que SQL Server aborta la petición y la deshace. | Sí |
| SQL Server, `transaction: false` | La sentencia en curso se paró y se deshizo. Lo que cambiaron las anteriores se queda, salvo lo que estuviera dentro de una transacción abierta por el propio script, que se deshace. | Sí |
| Postgres, MySQL, SQLite, con transacción | La sesión se cerró con la transacción abierta, así que el servidor la deshace y no se confirmó nada. | Sí |
| Postgres, MySQL, SQLite, `transaction: false` | La sesión se cerró, pero la sentencia en curso **puede terminar igualmente** en el servidor. Compruébalo antes de relanzarla. | No |

El límite cubre las sentencias, nunca el `COMMIT`. Si todas acaban a tiempo, el
script se confirma tarde lo que tarde. Así un timeout no puede caer entre
«COMMIT enviado» y «respuesta recibida». El log de auditoría empieza cada script
con una línea `-- timeout 300 s (default)`, y uno que se corta termina con
`CANCEL (…)` y el veredicto.

**Tu cliente MCP tiene su propio límite, y suele ser el más estricto:**

- **Claude Code** espera hasta el `"timeout"` del servidor (en ms, en su
  entrada de `.mcp.json`). Si no hay, usa `MCP_TOOL_TIMEOUT`, unas 28 horas por
  defecto. Además, a un servidor stdio que no manda progreso lo corta el límite
  de inactividad `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT`, que por defecto es de
  30 minutos. HuginnDB todavía no manda progreso, así que una carga de una hora
  necesita subir los dos; por ejemplo, `"timeout": 4200000` y
  `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT=0`. A los dos minutos, Claude Code pasa la
  llamada a segundo plano en vez de bloquear la conversación.
- **Claude Desktop**, según lo que han reportado otros usuarios, se rinde a los
  60 segundos con un servidor local, y ese límite no se puede cambiar. Las
  cargas largas no van por ahí.

Que el cliente se rinda no para a HuginnDB: la llamada sigue hasta su propio
timeout, confirma o deshace, y la respuesta no llega a nadie. Mantén
`timeout_seconds` por debajo del límite del cliente; así el error que vuelve es
el de HuginnDB, con el resultado dentro.

Un **modo asíncrono** quitaría la dependencia de la paciencia del cliente:
lanzar el script, recibir un id y consultar su estado. Todavía no existe.

### Lecturas: el mismo timeout, y un cliente que se rinde las para

Una lectura tiene **180 segundos** por defecto: el `--read-timeout-secs` del
servidor MCP, dentro del timeout MCP de la conexión (300 segundos, o menos si el
techo de la conexión es más bajo). Los 180 están para terminar antes de que el
cliente se rinda. Un cliente probado en la práctica abandona la llamada a los
240 segundos sin cancelarla, y una lectura que seguía hasta los 300 cargaba el
servidor un minuto para nadie. Bájalo si tu cliente espera menos; no puede
pasar de 300. Una lectura no acepta `timeout_seconds`. Una lectura que tarda
tanto suele tener un mal plan, y lo que toca es abaratarla, no darle más tiempo.

El tiempo es de la **llamada**, no de cada sentencia. `run_queries` da a toda
su lista un único tiempo de lectura: cada sentencia recibe lo que dejaron las
anteriores, y cuando se agota, las que quedan vuelven como
`{"skipped": "not run: …"}` sin llegar a enviarse. Antes cada sentencia tenía
el límite entero, así que cuatro lecturas lentas podían retener al cliente
cuatro veces más de lo que estaba dispuesto a esperar.

**Lecturas a la vez, por conexión.** Las llamadas en paralelo de un modelo
llegan a la app a la vez, cada una por una conexión propia. Las lecturas contra
bases de datos distintas no se esperan entre sí. Contra una misma conexión,
como mucho **2** lecturas de IA corren a la vez (clientes MCP y panel de IA,
todos juntos), y las demás esperan su turno. Cambia el límite por conexión en
Ajustes → MCP (el tercer número, de 1 a 16). Mantenlo bajo contra un servidor
de producción.

La espera cuenta contra el tiempo de la lectura. Si se le acaba mientras
espera, no llega a enviarse y vuelve como `not_started`, diciendo cuántos
huecos tiene la conexión. Una lectura que haya esperado lo indica con
`queued_ms`. Manda las lecturas pesadas de una en una.

**Una lectura se puede parar.** `running_queries` lista las lecturas de IA de
una conexión, en cola o en marcha, por su `query_id`. `cancel_query` para una:
si estaba en cola no llega a enviarse, y si estaba en marcha se para donde
corre, igual que cuando se le acaba el tiempo (véase la tabla de abajo). La
llamada que la envió termina con
`query stopped (not applied): query q-… was stopped by cancel_query`. Cuando
una lectura vuelve como `still_running` o `unknown`, párala así en vez de
mandar más trabajo encima.

Cada lectura lleva nombre. `run_query` y cada hueco de `run_queries` traen un
`query_id`. Cuando se acaba el tiempo, el `data` del error (o el `timeout` del
hueco) dice cómo terminó:

```json
{
  "query_id": "q-3f9c0a1b2c4d",
  "connection_id": "tiles-bc13",
  "sql_head": "SELECT o.[Object ID] FROM [Object Metadata] o WHERE …",
  "elapsed_ms": 180012,
  "limit_secs": 180,
  "state": "cancelled",
  "verdict": "The session was closed, and SQL Server stops the request …"
}
```

| `state` | Significado |
| --- | --- |
| `not_started` | No quedó libre ninguna sesión a tiempo; la sentencia no llegó a enviarse. Se puede repetir más tarde. |
| `cancelled` | El servidor la paró (véase la tabla de abajo). |
| `still_running` | Sigue corriendo (SQLite esperando un bloqueo). No la repitas todavía. |
| `unknown` | Se mandó la parada pero sin confirmación; el servidor puede seguir con ella hasta que vuelva a escribir al cliente. No la repitas todavía. |

Cuando se acaba el tiempo, HuginnDB **para la sentencia en el servidor** y
cierra su sesión, que nunca vuelve al pool:

| Driver | Cómo se para |
| --- | --- |
| SQL Server | Se cierra la sesión (o el servidor reconoce una cancelación), y SQL Server aborta la petición de un cliente que se desconecta. |
| Postgres | `pg_cancel_backend` sobre el backend de la lectura, desde otra conexión. |
| MySQL / MariaDB | `KILL QUERY` sobre el id de conexión de la lectura, desde otra conexión. |
| MongoDB | La operación lleva un `maxTimeMS`, así que la para el propio servidor. |
| SQLite | No se puede parar una vez en marcha: termina en segundo plano, en una conexión sacada del pool, y no cambia nada. |

En Postgres y MySQL no bastaría con cerrar el socket: solo se enteran de que el
cliente ha desaparecido cuando vuelven a escribirle, y un `GROUP BY` no escribe
nada hasta que termina.

**Un cliente que se rinde también para la lectura.** Cuando el cliente MCP
cancela la llamada (Claude Desktop lo hace a los 60 segundos, más o menos),
HuginnDB la suelta y para la sentencia del mismo modo, en vez de dejar que
cargue el servidor para nadie. El error de un timeout dice qué ha pasado y le
pide al modelo que no relance la misma lectura sin mirar antes su plan.

Las escrituras no se cortan cuando el cliente se rinde: una escritura enviada
termina y queda en la auditoría, para que se sepa cómo acabó.

### Índices: por qué las dos herramientas de escritura son solo de MongoDB

En los drivers SQL un índice se crea con `CREATE INDEX`, que `run_write` alcanza
en `full` y que es estrictamente más expresivo que cualquier forma portable —
`USING gin`, `INCLUDE`, un predicado parcial, un índice sobre expresión. Una
herramienta tendría que aplanar todo eso en un conjunto fijo de campos, y el
vocabulario de índices del lado SQL de HuginnDB es deliberadamente estrecho
(nombre, columnas, unique) porque existe para que el editor de estructura lo
*diffee*, no para describir cualquier índice que un servidor sepa construir.
Exponerlo como herramienta sería un retroceso.

MongoDB es el caso opuesto: hasta 1.19.0 la gramática mongosh no tenía
`createIndex` en absoluto, así que la operación no era alcanzable *por ninguna
vía*. Ahora existen las dos — las dos herramientas y
`db.coll.createIndex(...)` por `run_write` — y comparten una sola
implementación.

No hay herramienta para «editar» un índice porque MongoDB no puede alterarlo en
sitio: reemplazarlo es `drop_index` y luego `create_index`, y dejarlo en dos
llamadas mantiene visible para quien llama la ventana en la que el índice no
existe. Ocultar un índice (`collMod`) se alcanza por `run_write` como
`db.coll.hideIndex("nombre")` — la forma reversible de ensayar un borrado.

### Pulse: cómo `pulse_metrics` llega al histórico del muestreador

`pulse_metrics` lee `pulse.db` — el fichero SQLite en el que el propio
muestreador en segundo plano de HuginnDB escribe una lectura cada 60 segundos
por cada conexión con el muestreador de histórico de Pulse activado
(Ajustes → Pulse). Llegar hasta él no necesita ningún tratamiento especial
para ninguna de las dos formas en que corre este conector:

- **Con el puente de la app de escritorio activo**, esta herramienta (como
  cualquier otra) la sirve la app, así que lee directamente el propio
  manejador de `pulse.db` de la app.
- **En modo sidecar independiente**, el conector abre el *mismo* fichero en
  la misma ruta — `pulse.db` vive junto a `profiles.json` en el directorio de
  configuración de la plataforma, resuelto de forma idéntica por los dos
  procesos — y solo llega a ejecutar un `SELECT` contra él. Nunca ejecuta el
  muestreador él mismo (ese bucle solo arranca dentro de la secuencia de
  lanzamiento de la propia app de escritorio), así que no hay ninguna vía de
  escritura que proteger; el modo de journal WAL de este fichero, que usa
  siempre, ya permite cualquier número de lectores concurrentes junto al
  único escritor de la app.

En cualquiera de los dos casos, una respuesta vacía significa que el
muestreador de Pulse nunca se ha ejecutado para esa conexión — actívalo en
Ajustes, espera una lectura o dos, y pregunta de nuevo.

## SQL: llegar a otra base de datos del mismo servidor

Una conexión de SQL Server, MySQL o Postgres está ligada a una base de datos
(su `database` en `list_connections`), o a ninguna. Para trabajar en otra base
del mismo servidor, pasa `database` a `list_tables`, `describe_table`,
`list_indexes`, `browse_table`, `run_query`, `run_queries`, `run_write`,
`run_writes`, `insert_row`, `update_cell`, `delete_rows`, `save_view`,
`drop_view` o `pulse_explain`. El conector abre una sesión en esa base igual
que el explorador de esquema cuando la expandes, y la conserva para la
siguiente llamada. `schema` sigue siendo lo que es en SQL: un espacio de
nombres dentro de la base (`dbo`, `public`), nunca la base en sí.

- Con HuginnDB abierto, la app abre esa sesión y la cuenta en el presupuesto
  de conexiones del servidor como cualquier base que expandas en el
  explorador.
- Sin la app, el conector la abre él mismo y necesita sitio en su propio
  presupuesto. El pool de la propia conexión deja sitio para una sesión de
  base de datos cuando el presupuesto lo permite, igual que la app, y una
  sesión ociosa en otra base del mismo servidor se cierra para hacer sitio a
  la siguiente (se vuelve a abrir sola cuando una llamada nombra otra vez esa
  base). El `--max-connections 2` por defecto no da para las dos, así que una
  llamada que nombra una base se rechaza indicando el presupuesto que sí
  cabe: `--max-connections 4` para una conexión y una base. Si el límite
  propio de la conexión en HuginnDB es el menor de los dos, el mensaje nombra
  ese límite. Si no, abre la app o, en MySQL y SQL Server, nombra la base en
  la sentencia (`SELECT … FROM otra_bd.dbo.clientes`).
- Una base que la política de la organización oculta a la IA se rechaza antes
  de abrir ninguna sesión.
- SQLite rechaza `database`: un fichero es una sola base.

Hasta la 1.40, un `database` pasado a una conexión SQL se ignoraba sin
avisar y la llamada respondía con la base propia de la conexión. Además, ahora
toda herramienta rechaza, nombrándolo, un argumento que no admite en lugar de
descartarlo.

## MongoDB: apuntar a una base de datos en una conexión multi-base

Una conexión de MongoDB sin base de datos por defecto (`list_connections`
devuelve `database: ""` — la URI no tiene `/nombrebd`) no puede ejecutar
ninguna herramienta a nivel de tabla hasta que sepa qué base de datos usar,
ya que no hay nada equivalente a un catálogo SQL al que recurrir. Pasa el
nombre de la base de datos mediante:

- `schema` en `list_tables`, `describe_table`, `list_indexes`,
  `browse_table`, `save_view` y `drop_view`.
- `database` en `run_query` / `run_write` / `run_queries` / `run_writes` (su
  `sql` a secas no tiene campo para esto).

El servidor lo resuelve igual que el explorador de esquema de la app de
escritorio cuando expandes una base de datos — reutilizando el mismo cliente
de MongoDB y re-etiquetándolo, sin nueva conexión ni reautenticación — y lo
cachea, así que llamadas repetidas para la misma base de datos en la misma
conexión son baratas. Una conexión de una sola base de datos (con
`/nombrebd` ya en su URI) ignora esto — solo hace falta cuando
`list_connections` muestra un `database` vacío.

## Añadir conexiones: que el asistente escriba un fichero de importación

El conector no tiene ninguna herramienta que cree, edite o borre una conexión, y
es a propósito. Todo lo anterior se apoya en una regla: el asistente solo llega
a las conexiones que *tú* has configurado y expuesto. Una herramienta que las
creara le dejaría decidir adónde se conecta HuginnDB, y la contraseña tendría
que pasar por la conversación, que el cliente suele enviar a un modelo alojado
en otra parte.

Lo que sí puede hacer es ahorrarte el tecleo. Pídele que escriba un **fichero
de importación de perfiles sin secretos** e impórtalo tú:

1. El asistente escribe un fichero `.json` con el formato de abajo.
2. **Archivo → Importar perfiles** lo abre. El diálogo muestra lo que va a
   añadir y qué hacer con cualquier perfil que choque con uno que ya tengas.
3. Cada conexión importada pide su contraseña antes de conectar. Ábrela en el
   diálogo de conexión para ponerla, y también la contraseña SSH o la frase de
   paso de la clave si lleva túnel.

Lo que importas es solo tuyo. Es **local** (no está ligado a ningún origen
compartido, así que publicarlo en uno sigue siendo decisión tuya), **no está
expuesto** ni al conector MCP ni al panel de IA (el importador quita las dos
cosas, diga lo que diga el fichero) y conserva el nombre que le da el fichero,
con un sufijo si ya existe una conexión con ese nombre.

Basta con un prompt de este estilo:

> Escribe un fichero de importación de perfiles de HuginnDB, sin contraseñas,
> para estas conexiones: …. El formato está en la guía del MCP de HuginnDB, en
> «Añadir conexiones».

### El formato del fichero

```json
{
  "meta": {
    "version": 1,
    "app": "huginndb",
    "kind": "profiles",
    "exported_at": "2026-10-26T09:00:00Z",
    "encrypted": false
  },
  "profiles": [
    {
      "id": "import-pg-orders",
      "name": "Pedidos · producción",
      "driver": "postgres",
      "host": "pg.example.internal",
      "port": 5432,
      "database": "orders",
      "username": "orders_reader",
      "ssl": true,
      "group": "Acme",
      "secrets": null
    }
  ]
}
```

`meta` es fijo salvo `exported_at`, que admite cualquier marca de tiempo (por
convención, RFC 3339). `encrypted` es `false` y cada `secrets` es `null` o no
aparece: eso es lo que significa «sin secretos». Un fichero con
`encrypted: true` pide una frase de paso, y solo lo escribe la exportación de
la propia HuginnDB.

Los nombres de campo van en `snake_case`. Cada perfil necesita estos siete:

| Campo | Valor |
| --- | --- |
| `id` | Cualquier texto que no se repita dentro del fichero. El importador lo sustituye por un id nuevo, así que no tiene que coincidir con nada. |
| `name` | Lo que muestra la lista de conexiones. |
| `driver` | `postgres`, `mysql`, `sqlite`, `mongodb` o `sqlserver`. |
| `host` | Nombre de host o IP. `""` en SQLite. |
| `port` | `0` significa el puerto por defecto del driver. |
| `database` | La base de datos que se abre, o la ruta del fichero en SQLite. En un driver de servidor, `""` conecta al servidor y te deja elegir la base de datos en el explorador. |
| `username` | El usuario de la base de datos. `""` en SQLite. |

Y estos son opcionales:

| Campo | Valor |
| --- | --- |
| `ssl` | `true` para negociar TLS. Por defecto, `false`. |
| `group` | Etiqueta de carpeta en la lista de conexiones. Las conexiones con la misma etiqueta salen juntas. |
| `ssh_tunnel` | `{ "host", "port", "username", "auth", "host_key_policy" }`. `auth` es `{ "kind": "password" }` o `{ "kind": "key", "path": "…" }`; `host_key_policy` es `accept-new` (por defecto), `strict` o `accept-any`. Con túnel, `host` y `port` son la base de datos vista *desde el servidor SSH*. |
| `connection_string` | Solo MongoDB: una URI `mongodb://` o `mongodb+srv://`, que se usa en lugar de `host`/`port`/`database`. |
| `auth_source` | Solo MongoDB: la base de datos de autenticación, normalmente `admin`. |
| `mssql` | Solo SQL Server: `{ "instance", "trust_server_certificate", "auth" }`. `auth` es `sql` (por defecto) o `windows` (`DOMINIO\usuario` + contraseña, solo en builds de Windows). |
| `visible_databases` | Una lista de nombres que limita qué bases de datos muestra el explorador. |
| `operation_timeout_secs` | Timeout de las lecturas que la app lanza por su cuenta (listar tablas, describir una). Si no está, se usa el ajuste global. |

Todo lo demás, fuera. En concreto:

- **Ninguna credencial en ningún sitio.** Ni en `secrets` ni dentro de un
  `connection_string` de MongoDB (`mongodb://usuario:contraseña@…`): la URI se
  guarda tal cual en `profiles.json`, en texto plano. Pon el usuario en
  `username` y deja la contraseña para el paso de importación. HuginnDB la saca
  del llavero del sistema al conectar.
- **Sin `origin_id`.** Liga una conexión a un origen compartido, y un fichero
  escrito a mano no tiene ningún origen al que ligarla.
- `mcp_exposed`, `mcp_write`, `mcp_max_rows`, `ai_enabled` y `ai_rows_allowed` no sirven de
  nada: el importador quita los permisos de exposición, y lo que el asistente
  puede hacer con una conexión se decide en **Ajustes → MCP** y **Ajustes →
  IA**, no en el fichero que la creó.

### Un perfil por driver

Cada objeto de abajo va en el array `profiles` del fichero de arriba.

**PostgreSQL**, con TLS:

```json
{
  "id": "import-pg",
  "name": "Pedidos · producción",
  "driver": "postgres",
  "host": "pg.example.internal",
  "port": 5432,
  "database": "orders",
  "username": "orders_reader",
  "ssl": true,
  "group": "Acme"
}
```

**MySQL**, por un túnel SSH con clave, sin base de datos fija:

```json
{
  "id": "import-mysql",
  "name": "Tienda · staging",
  "driver": "mysql",
  "host": "127.0.0.1",
  "port": 3306,
  "database": "",
  "username": "shop",
  "group": "Acme",
  "ssh_tunnel": {
    "host": "bastion.example.internal",
    "port": 22,
    "username": "deploy",
    "auth": { "kind": "key", "path": "C:\\Users\\me\\.ssh\\id_ed25519" },
    "host_key_policy": "accept-new"
  }
}
```

**SQLite**, un fichero local. No hay con qué iniciar sesión, así que queda
lista nada más importarla:

```json
{
  "id": "import-sqlite",
  "name": "Ejemplo Chinook",
  "driver": "sqlite",
  "host": "",
  "port": 0,
  "database": "C:\\data\\chinook.db",
  "username": ""
}
```

**MongoDB**, desde una URI sin credenciales:

```json
{
  "id": "import-mongo",
  "name": "Eventos · producción",
  "driver": "mongodb",
  "host": "mongo.example.internal",
  "port": 27017,
  "database": "",
  "username": "events_reader",
  "connection_string": "mongodb://mongo.example.internal:27017/?authSource=admin",
  "auth_source": "admin",
  "group": "Acme"
}
```

**SQL Server**, con un login SQL contra una instancia con certificado
autofirmado:

```json
{
  "id": "import-mssql",
  "name": "ERP · producción",
  "driver": "sqlserver",
  "host": "sql.example.internal",
  "port": 1433,
  "database": "erp",
  "username": "erp_reader",
  "mssql": {
    "instance": null,
    "trust_server_certificate": true,
    "auth": "sql"
  },
  "group": "Acme"
}
```

Un test del backend (`commands::connection`) importa cada ejemplo de esta
sección, así que un cambio de formato que los rompa hace fallar la build en
lugar de dejar esta guía desactualizada.

## Seguridad

- **Escrituras controladas por conexión.** Cada conexión expuesta tiene un
  nivel de escritura, configurado en **Ajustes → MCP** y guardado en
  `profiles.json`:
  - **`read-only`** (por defecto) — solo lecturas. `run_query` acepta
    `SELECT` / `WITH` / `SHOW` / `EXPLAIN` / `PRAGMA` (SQL) o
    `find`/`aggregate`/`countDocuments`/`distinct` (MongoDB), clasificado con
    el mismo clasificador de operaciones que usa el editor de consultas de
    escritorio — no una simple coincidencia de palabras clave SQL, así que las
    lecturas de mongosh no se confunden con escrituras. `VALUES (…)` y el
    `TABLE t` de Postgres también son lecturas, y una marca de orden de bytes
    (BOM) o un comentario delante de la sentencia no cambian su nivel. Una
    sentencia de MongoDB que la gramática no sabe leer (un literal de
    expresión regular, `.toArray()`, un método que no tiene) se rechaza como
    *ilegible*, con el motivo del parser, no como escritura. Toda herramienta
    de escritura se rechaza.
  - **`data`** — añade DML a nivel de fila: `INSERT`/`UPDATE`/`DELETE` vía
    `run_write`, más las herramientas `insert_row` / `update_cell` /
    `delete_rows` / `run_writes`. Sin cambios de esquema.
  - **`full`** — añade DDL (`CREATE`/`DROP`/`ALTER`/`TRUNCATE`/…) vía
    `run_write`, más las herramientas `save_view` / `drop_view` /
    `create_index` / `drop_index`. En MongoDB este es también el nivel de
    `createIndex`/`dropIndex`/`hideIndex`, `drop()` y `renameCollection` vía
    `run_write`.

  Un índice y un *namespace* también son esquema, por la misma razón y con la
  misma consecuencia: `create_index` y `drop_index` viven en `full`, igual que
  cualquier sentencia de MongoDB que toque un índice o la existencia de una
  colección.

  Una vista es esquema, y eso deja su gestión en `full` y no en `data`. Suena
  raro por un segundo — eliminar una *vista* pide `full` mientras que borrar
  *filas* solo pide `data` — y es la misma asimetría que ya existe entre
  `DROP TABLE` y `DELETE FROM`. Es además la única respuesta coherente: el
  `CREATE OR REPLACE VIEW` que podrías escribir a mano por `run_write` está
  clasificado como DDL, así que una conexión en `data` lo tiene rechazado, y
  una herramienta que permitiera el mismo cambio devolvería justo lo que el
  nivel acaba de negar. El `preview: true` de `save_view` es una excepción de
  verdad, no un agujero: construye las sentencias y no ejecuta nada, así que
  está clasificado como lectura y funciona en cualquier nivel.

  El nivel se relee de disco en **cada intento de escritura**, así que
  cambiarlo en la app surte efecto sin reiniciar el cliente de IA.
- **La aprobación la da el cliente.** El conector es un proceso headless que
  lanza tu cliente MCP; no puede mostrar un prompt. La aprobación por acción
  («¿permitir esta herramienta?») la pide el cliente (Claude Code / Desktop /
  Cursor la piden). El papel del conector es la *política* (qué se permite) y
  la *auditoría*. Son dos puertas independientes, y un nivel `full` es un
  *techo*, no una instrucción para el cliente — ver [Cuando el bloqueo viene
  del cliente, no del
  conector](#cuando-el-bloqueo-viene-del-cliente-no-del-conector).
- **Log de auditoría.** Cada escritura (éxito o fallo) añade una línea a
  `mcp-audit.log`, en el mismo directorio de configuración que `profiles.json`.
  Las lecturas no se registran, así que el fichero es un registro limpio de las
  operaciones que cambian estado.
- **Guarda anti-relación-entera.** Un `UPDATE`/`DELETE` sin `WHERE` en
  `run_write` se rechaza de plano, en cualquier nivel — añade un predicado
  explícito (`WHERE 1=1` si de verdad quieres todas las filas). MongoDB entra
  en la misma guarda: `updateMany({})` y `deleteMany({})` se rechazan, y la
  forma de decir que lo quieres es un predicado trivialmente cierto, p. ej.
  `deleteMany({_id: {$exists: true}})`. `drop()` queda fuera: su alcance no es
  ambiguo y ya está detrás de `full`, exactamente como `DROP TABLE`.
- **Kill-switch global.** `--read-only` fuerza todas las conexiones a solo
  lectura sin importar su nivel guardado.
- **Exposición opt-in.** Solo son alcanzables las conexiones marcadas en
  Ajustes → MCP (o nombradas por `--connections`); cualquier otra llamada se
  rechaza, y el *nombre* de una conexión solo puede resolver a una que ya esté
  expuesta. La exposición se relee en cada llamada, así que desmarcar una le
  quita el acceso a un cliente en marcha de inmediato. Además es estrictamente
  local: una sincronización de origen compartido nunca la cambia y se limpia al
  importar perfiles, así que ni un publicador ni un fichero que hayas importado
  pueden exponer una base de datos en tu máquina.
- **Sin texto plano nuevo.** Las contraseñas se leen del llavero del sistema
  en el momento de conectar, igual que la app de escritorio. El conector
  nunca las registra ni las persiste (el log de auditoría registra sentencias
  y recuentos de filas, nunca credenciales).
- **Límite de filas.** Todo conjunto de resultados está acotado — por conexión,
  con un valor por defecto y un techo opcional de la política; véase
  [Límite de filas](#límite-de-filas).

### Cuando el bloqueo viene del cliente, no del conector

Una escritura la puede rechazar *cualquiera* de las dos puertas, y cada una
responde a un dueño distinto. El síntoma que despista: una conexión en `full`
en Ajustes → MCP y el asistente diciendo aun así que no puede ejecutar un
`CREATE`/`ALTER`/`DROP`.

Distinguirlas lleva un segundo:

| | Rechazo del conector | Bloqueo del cliente |
| --- | --- | --- |
| Qué ves | Un *resultado* de la herramienta nombrando el nivel: *«connection … has MCP write policy "read-only", which does not permit this operation (needs at least "full")»* | La denegación del propio cliente. En el modo auto de Claude Code el motivo suele ser el texto fijo `Blocked by classifier` |
| `mcp-audit.log` | Se añadió una línea (los rechazos también se registran) | **Nada** — la llamada nunca llegó al conector |
| Quién lo cambia | Tú, en HuginnDB → Ajustes → MCP | Quien ejecuta el cliente de IA, en *su* configuración |

En concreto con Claude Code: en [modo auto](https://code.claude.com/docs/en/permission-modes#eliminate-prompts-with-auto-mode)
un segundo modelo — el clasificador — revisa cada acción en lugar de
preguntarle al usuario, y las llamadas a herramientas MCP pasan por ahí. Su
lista de bloqueos por defecto incluye *«production deploys and migrations»* y
*«modifying shared infrastructure»*, y hasta que nombres objetivos concretos
trata cualquier host o namespace cuyo nombre lleve `prod` como objetivo remoto
sensible. Un DDL contra un servidor de base de datos real encaja justo ahí,
diga lo que diga la política de HuginnDB — y el clasificador no tiene forma de
saber que el servidor es una instancia de pruebas desechable si nadie se lo
dice.

Los arreglos viven todos en el lado del cliente, y todos son decisión de la
persona que lo ejecuta — el conector no puede ni debe intentar influir en ellos:

- **Puntual:** abrir `/permissions` → **Recently denied** y pulsar `r` sobre la
  entrada para reintentarla con aprobación manual.
- **Ser específico en la petición.** La intención explícita del usuario levanta
  los bloqueos blandos del clasificador; una genérica no. *«ordena el esquema»*
  no autoriza un DDL, *«ejecuta este `ALTER TABLE` en la base `sandbox`»* sí.
- **Pre-aprobar la herramienta** con una [regla
  allow](https://code.claude.com/docs/en/permissions#permission-rule-syntax) en
  `~/.claude/settings.json`, que se resuelve *antes* de que corra el
  clasificador. El segmento del servidor tiene que ser literal — un glob sin
  anclar se ignora:

  ```json
  {
    "permissions": {
      "allow": ["mcp__huginndb__run_query"]
    }
  }
  ```

- **Dar contexto al clasificador** sobre la base de datos con entradas
  [`autoMode`](https://code.claude.com/docs/en/auto-mode-config) (solo en
  settings de usuario o gestionados — el clasificador ignora a propósito el
  `.claude/settings.json` del repo). Mantén `"$defaults"` o reemplazas las
  reglas integradas por completo:

  ```json
  {
    "autoMode": {
      "environment": ["$defaults", "Key internal services: the `sandbox` SQL Server instance at db-test.example.internal is a disposable test database, restored nightly from a fixture"],
      "allow": ["$defaults", "Schema changes on the `sandbox` database through the huginndb MCP connector are allowed: it holds no production data"]
    }
  }
  ```

- **O salir del modo auto** (Shift+Tab → Manual) y aprobar cada llamada a mano.

Nada de esto afloja el conector: su política se relee de disco en cada intento
de escritura y se aplica *después* de que el cliente haya aprobado la llamada,
así que una conexión dejada en `read-only` sigue siendo de solo lectura por
permisiva que sea la configuración del cliente. Esa asimetría es justamente el
punto — el cliente controla *a este asistente en esta máquina*, el nivel de
escritura controla *la base de datos*.

## Drivers soportados

PostgreSQL, MySQL, SQLite, MongoDB y Microsoft SQL Server — los mismos
drivers que la app de escritorio, mediante el mismo código de backend.

Las herramientas de lectura funcionan igual en todos, y también las de
escritura a nivel de fila (`insert_row`, `update_cell`, `delete_rows`).

Las vistas funcionan en los cinco: `save_view` crea, redefine y renombra una
vista en todos los drivers (en SQL Server mediante `ALTER VIEW`, conservando las
opciones `SCHEMABINDING` / `VIEW_METADATA` de la vista y sus permisos),
`describe_table` informa de su definición y `drop_view` la elimina.

`create_index` y `drop_index` son solo de MongoDB y devuelven un error de
«driver no soportado» en el resto; `list_indexes` lee en los cinco. Ver
[Índices: por qué las dos herramientas de escritura son solo de
MongoDB](#índices-por-qué-las-dos-herramientas-de-escritura-son-solo-de-mongodb).

No hay herramienta para editar la estructura de una *tabla* en ningún driver.
Se dejó fuera a propósito (ver
[`MCP_CONNECTOR_ROADMAP.md`](MCP_CONNECTOR_ROADMAP.md)): hacer que un asistente
sintetice una lista de columnas completa, con tipos, nulabilidad, valores por
defecto y claves, es peor que hacerle emitir `ALTER TABLE` por `run_write`, que
`full` permite. Ese argumento va del *tamaño del DTO*, y por eso no se traslada
a los índices de MongoDB: la especificación de un índice es un documento de
claves y un puñado de flags, más cerca de `save_view` que de una tabla.
