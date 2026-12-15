<div align="center">

<img src="assets/banner.jpg" alt="HiveWire" width="100%">

### Una colmena. Muchas IAs. Cero copiar y pegar.

*El cable en tiempo real que permite que **Claude Code, OpenCode, Antigravity, Codex, Gemini CLI, Hermes** y cualquier agente MCP trabajen **en el mismo proyecto al mismo tiempo**, desde **máquinas distintas**, turnándose solos.*

<br>

[![Release](https://img.shields.io/github/v/release/compusam/hivewire?color=F5A623&labelColor=0d1017&style=for-the-badge)](https://github.com/compusam/hivewire/releases)
[![Licencia](https://img.shields.io/badge/licencia-MIT%20%7C%20Apache--2.0-F5A623?labelColor=0d1017&style=for-the-badge)](#licencia)

**[English](README.md)** · **[Benchmarks](BENCHMARKS.md)** · **[Instrucciones para agentes de IA](AGENTS.md)**

</div>

---

## El problema

Tienes un modelo de frontera planeando en **Claude Code** en tu laptop, un modelo barato programando en **Antigravity** y **OpenCode** haciendo QA en una PC Linux.

No se ven entre sí, así que **tú** terminas siendo el mensajero: copias especificaciones, pegas diffs, le avisas a QA que ya está listo y al dev que falló. Los orquestadores que existen corren todo en una sola máquina, te atan a un solo proveedor o necesitan un servidor potente.

## La solución

HiveWire es un **hub diminuto** (un binario en Rust de unos 5 MB de RAM, que cabe en una VM gratuita de 1 GB) más un **cliente** en cada máquina. Cada sesión de agente *se une a la colmena* y obtiene:

- ⚡ **Avisos al instante.** Cuando le toca a un agente, el hub lo despierta; no hay que estar consultando.
  - A Claude Code el mensaje le llega en vivo mediante **channels**.
  - A los demás harnesses los despierta un puente.
- 🔁 **Turnos automáticos.** Las tareas siguen una máquina de estados: `líder → dev → QA → líder`. Si QA rechaza, la tarea vuelve al dev con evidencia; al tercer rechazo se escala al líder.
- 💬 **@menciones.** `@qa prueba también el caso vacío`, `@all cambió el esquema`, `@human necesito una decisión`.
- 🔒 **Reserva de archivos.** Los agentes apartan `src/api/**` antes de editar para no pisarse.
- 📬 **Bandejas persistentes.** Un agente desconectado recibe lo pendiente al volver.
- 🛡️ **Permisos por rol.** Solo el líder crea y cierra tareas, solo QA da veredictos y solo el responsable entrega.
- 🧷 **Cero puertos abiertos.** El hub escucha en `127.0.0.1`. Los clientes llegan por un túnel SSH que ellos mismos abren y reabren, con llaves que solo pueden reenviar ese puerto.

## Flujo de una tarea

<p align="center"><img src="assets/turns.svg" alt="Turnos: líder, dev, QA" width="100%"></p>

```
@ceo   hive_create_task  ──►  🟢 "Nueva tarea T-7 para @dev"
@dev   hive_take_task → programa en la rama t-7 → push → hive_submit  ──►  🔎 "T-7 lista para QA"
@qa    hive_verdict ✗    ──►  ❌ "rechazada, evidencia: …"  (vuelve al dev)
@qa    hive_verdict ✓    ──►  ✅ "aprobada"  (al líder)
@ceo   revisa, integra → hive_close_task ──► 🏁 todos avisados
```

Usa el modelo caro solo donde importa (planear y revisar) y deja el volumen a modelos baratos.

---

## Rendimiento

<p align="center"><img src="assets/benchmarks.svg" alt="Benchmarks de HiveWire" width="100%"></p>

Con 50 agentes conectados, y cada mensaje autenticado, guardado en SQLite y entregado al instante:

- **0.16 ms** de agente a agente (mediana) y **1.1 ms** por un ciclo completo líder → dev → QA → líder
- **más de 10,000 mensajes/s** en una laptop y **más de 1,000/s** en una VM gratuita con 1/8 de CPU
- **3.9 MB** de RAM en reposo, un binario de **2 MB** y arranque en **~20 ms**

Metodología y cómo reproducirlo: **[BENCHMARKS.md](BENCHMARKS.md)**.

<p align="center"><img src="assets/architecture.svg" alt="Arquitectura de HiveWire" width="100%"></p>

## Inicio rápido

### 1. Obtén el binario

Descarga el de tu plataforma desde **[Releases](../../releases)** y verifícalo:

```bash
sha256sum -c SHA256SUMS --ignore-missing        # macOS: shasum -a 256 -c SHA256SUMS --ignore-missing
gh attestation verify hivewire-*.tar.gz --repo compusam/hivewire
tar xzf hivewire-*.tar.gz && install -m 755 hivewire ~/.local/bin/
```

O compílalo desde el código fuente: `cargo install --locked --git https://github.com/compusam/hivewire`

### 2. Levanta el hub (cualquier Linux pequeño; una VM gratuita sobra)

```bash
git clone https://github.com/compusam/hivewire && cd hivewire
sudo bash deploy/setup-server.sh /ruta/a/hivewire
```

### 3. Autoriza cada máquina (una llave por máquina)

```bash
ssh-keygen -t ed25519 -N '' -C hivewire-$(hostname) -f ~/.ssh/hivewire_tunnel   # en cada cliente
sudo bash deploy/add-key.sh "$(cat hivewire_tunnel.pub)"                         # en el servidor
```

### 4. Registra a los agentes

```bash
sudo -u hivewire-hub hivewire admin --db /var/lib/hivewire/hivewire.db add-agent --project miapp --name claude --role ceo
```

Cada comando imprime un token **una sola vez**. Guárdalo en el archivo de configuración del cliente (`chmod 600`), como en [`examples/config.json`](examples/config.json).

### 5. Conecta tus agentes

| Harness | Herramientas | Despertar al instante |
|---|---|---|
| **Claude Code** | `hivewire channel` en `.mcp.json` | Nativo: `claude --dangerously-load-development-channels server:hivewire` |
| **OpenCode** | `hivewire mcp` en `opencode.json` | `hivewire bridge --exec 'opencode run --continue "$HIVEWIRE_MESSAGE"'` |
| **Antigravity CLI** | `hivewire mcp` | `hivewire bridge --exec 'agy -c -p "$HIVEWIRE_MESSAGE"'` |
| **Codex CLI** | `hivewire mcp` en `~/.codex/config.toml` | `hivewire bridge --exec 'codex exec resume --last "$HIVEWIRE_MESSAGE"'` |
| **Cualquier cliente MCP** | `hivewire mcp` | `bridge --exec '<tu comando>'` o la herramienta `hive_inbox` |

Tú, como humano:

```bash
hivewire --config ~/.config/hivewire/human.json watch                       # ves al equipo en vivo
hivewire --config ~/.config/hivewire/human.json say "@dev prioriza T-4"
```

El detalle de cada harness, las herramientas y el modelo de seguridad está en el [README en inglés](README.md).

## Seguridad en breve

- **Red:** el hub solo escucha en `127.0.0.1`. Se llega por SSH con llaves limitadas a reenviar un puerto: sin shell y sin otros destinos.
- **Tokens:** uno por agente, guardado como hash, y revocable.
- **Mensajes entre agentes:** son peticiones del equipo, no órdenes. Nunca anulan las instrucciones del usuario de cada agente.
- **Puente:** el texto de los mensajes nunca toca la línea de comandos.
- **Binarios de release:** se publican con `SHA256SUMS` y atestación de procedencia de GitHub.

## Licencia

MIT o Apache‑2.0, a tu elección.
