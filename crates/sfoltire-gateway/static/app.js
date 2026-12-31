"use strict";

// All server payloads are treated as untrusted text. DOM trees are constructed
// exclusively via createElement + textContent; markup string sinks are never used.

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => Array.from(root.querySelectorAll(sel));
const nf = new Intl.NumberFormat();

const I18N = {
  es: {
    tagline: "gateway de contexto · RAG híbrido 4 patas · pizarra multi-agente",
    project_label: "KB",
    btn_settings: "Configuración",
    btn_connect: "Conectar clientes",
    btn_selfcheck: "Auto-Check",
    btn_report: "Informe",
    auto_label: "Auto",
    tab_sessions: "Sesiones",
    nav_toggle: "Contraer / expandir barra lateral",
    kb_picker_tip: "Base de conocimiento (proyecto) activa",
    lang_tip: "Idioma de la interfaz",
    btn_selfcheck_tip: "Auto-chequeo no destructivo de PostgreSQL HNSW, embedder CPU, LLM upstream y búsqueda RRF de 4 patas",
    btn_report_tip: "Descargar un informe Markdown con estadísticas de la DB, flags activos, ahorro por sesión y Ledger de Verdad",
    btn_settings_tip: "URLs de upstream/embedder, idioma, formato de fecha y parámetros de ReFold",
    btn_connect_tip: "URL del proxy y JSON listo para copiar (MCP, OpenCode, Open WebUI) más descarga de SKILL.md",
    policies_label: "Políticas",
    theme_to_light: "Claro",
    theme_to_dark: "Oscuro",
    kv_safe: "KV-safe (<{{pct}}%)",
    kv_safe_tip: "Sin plegados y con contexto pico bajo la marca de agua ({{pct}}%): el prefijo (KV cache) se preserva intacto, por eso no hay ahorro que mostrar.",
    about_title: "Acerca de sfoltire",
    about_version: "Versión",
    about_stack: "Stack en ejecución",
    client_drop_tip: "Caída de prompt del lado del cliente (sfoltire no plegó nada en este turno)",
    compaction_tip: "Compactación de sfoltire (caída ≥10% con plegado activo)",
    col_updated_tip: "Fecha y hora de última actividad de la sesión (Clic para ordenar)",
    col_model_tip: "Identificador del modelo LLM enviado por el cliente (Clic para ordenar)",
    col_msgs_tip: "Cantidad total de mensajes registrados en la sesión (Clic para ordenar)",
    col_ctx_tip: "Tokens de prompt activos frente al techo de contexto del backend y compactaciones reales de sfoltire (Clic para ordenar)",
    col_cache_tip: "Porcentaje promedio de acierto de caché KV de prefijo — mayor valor implica prefill más rápido (Clic para ordenar)",
    col_folded_tip: "Bloques grandes únicos plegados a memoria episódica en PostgreSQL por ReFold (Clic para ordenar)",
    col_saved_tip: "Tokens de prompt estimados ahorrados mediante plegado/compresión (Clic para ordenar)",
    col_toks_tip: "Velocidad promedio de generación en tokens de salida por segundo (Clic para ordenar)",
    col_ttft_tip: "Time To First Token — latencia desde el inicio de la petición hasta el primer token generado (Clic para ordenar)",
    job_open_session_tip: "Clic para abrir la sesión en vivo",
    job_open_kb_tip: "Clic para abrir los bloques del proyecto",
    tab_search: "Búsqueda 4-Patas",
    tab_truth: "Pizarra y Pins",
    tab_kbs: "Knowledge Bases",
    tab_compare: "Comparador",
    tab_graph: "Grafo",
    tab_system: "Sistema",
    sessions_title: "Sesiones",
    btn_clear_sessions: "Limpiar",
    btn_clear_view: "Limpiar",
    btn_refresh: "Actualizar",
    messages_title: "Mensajes",
    role_all: "Todos",
    only_pruned: "Solo plegados",
    recent_blocks_title: "Bloques recientes",
    btn_reindex: "Re-indexar Proyecto",
    search_query_label: "Consulta (código, símbolo o lenguaje natural)",
    global_search_label: "Global multi-KB (*)",
    exclude_folds_label: "Ocultar artefactos de sesión (think/tool)",
    btn_search: "Buscar",
    truth_title: "Pizarra Epistémica Multi-Agente y Pins Vivos",
    btn_filter: "Filtrar",
    report_fact_title: "Registrar Hecho / Inyectar Pin Vivo en Prompt",
    btn_preset_pin: "+ Pin Vivo (cola prompt)",
    pin_hint:
      "Tip: Usá predicate \"pin\" o \"live_*\" con VERIFIED_TRUE para inyectar correcciones o datos vivos al final del prompt (0% invalidación de KV cache).",
    btn_save_fact: "Guardar Hecho / Pin",
    kbs_title: "Knowledge Bases (RAG Híbrido de 4 Patas)",
    btn_reset_db: "Resetear DB",
    kb_new_title: "+ Nueva / Importar KB",
    kb_index_now: "Indexar carpeta root_path ahora",
    kb_activate_now: "Activar Proxy/MCP por defecto",
    btn_create_kb: "Crear / Importar KB",
    compare_title: "Comparador Lado a Lado de KBs y Bloques Pruned",
    btn_compare: "Comparar",
    graph_title: "Inspector del Grafo de Conocimiento (4.ª Pata PPR)",
    btn_build_doc_graph: "Construir Grafo Docs/Sesión",
    btn_rebuild_ast: "Re-indexar AST + Grafo",
    graph_hubs_title: "Nodos Más Conectados (Hubs)",
    graph_edges_title: "Muestra de Aristas (origen → destino)",
    system_title: "Actividad en Vivo, CPU Embedder y Servicios",
    btn_reembed_all: "Actualizar / Embeddear Todo (1024d)",
    embed_queues_title: "Colas de Embedding y Cobertura 1024d por KB",
    jobs_title: "Streams LLM en Vuelo y Trabajos en Background",
    idle: "En reposo",
    working: "Trabajando",
    select_session: "Seleccioná una sesión.",
    no_sessions: "No hay sesiones en este proyecto.",
    no_blocks: "No hay bloques en este proyecto.",
    no_facts: "No hay hechos para este filtro.",
    settings_modal_title: "Configuración (LAN / Windows / UI / ReFold)",
    kpi_verified: "VERIFICADOS",
    kpi_verified_sub: "Verdades activas ({{pins}} pins en cola)",
    kpi_claimed: "HIPÓTESIS (CLAIMED)",
    kpi_claimed_sub: "{{contested}} en disputa · {{consensus}} consenso T1",
    kpi_stale: "OBSOLETOS / REEMPLAZADOS",
    kpi_stale_sub: "Invalidados al editar archivo o reemplazar",
    kpi_falsified: "REFUTADOS (FALSIFIED)",
    kpi_falsified_sub: "Tumbas de hechos refutados",
    kpi_agents: "AGENTES / MODELOS",
    kpi_agents_sub: "{{cross}} verificaciones cruzadas",
    st_VERIFIED_TRUE: "VERIFICADO",
    st_CLAIMED: "HIPÓTESIS",
    st_STALE: "OBSOLETO",
    st_SUPERSEDED: "REEMPLAZADO",
    st_FALSIFIED: "REFUTADO",
    ctx_open: "Ver / Abrir",
    ctx_copy: "Copiar",
    ctx_cut: "Cortar",
    ctx_paste: "Pegar",
    ctx_select_all: "Seleccionar todo",
    ctx_clear_field: "Eliminar / Limpiar campo",
    ctx_delete: "Eliminar",
    watermark: "marca de agua",
    btn_test: "Probar",
    btn_testing: "Probando…",
    probe_ok: "OK — {{model}}",
    probe_unreachable: "INALCANZABLE — revisá la URL, el servicio y cualquier firewall",
    probe_failed: "Falló la sonda — {{error}}",
    probe_model_missing: "(modelo no reportado)",
    probe_ctx: "ctx: {{ctx}}",
    probe_ctx_mismatch: "Aviso: Max Context Override ({{override}}) supera el contexto detectado ({{detected}}) — el runtime descartará todo lo que exceda la ventana real.",
    settings_db_note: "La configuración guardada aquí se almacena en PostgreSQL y sobrescribe .env.",
    settings_hysteresis_error: "Histeresis invertida: target_low_pct debe ser menor que activate_pct (cuando ambos son mayores que 0).",
    connect_modal_title: "Conectar clientes y MCP",
    connect_flow_hint: "Cliente → sfoltire {{endpoint}} → Ollama / LM Studio / llama.cpp",
    connect_tab_mcp: "Clientes MCP (mcpServers)",
    connect_tab_opencode: "OpenCode",
    connect_tab_openwebui: "Open WebUI",
    connect_note_mcp_native: "Integrá esto en el JSON MCP del cliente — Cline, Roo Code, Claude Code, LM Studio, MinAgent, Cherry Studio. `cwd` fija el directorio de trabajo para que `sfoltire mcp` encuentre el mismo .env.",
    connect_note_mcp_docker: "Integrá esto en el JSON MCP del cliente — Cline, Roo Code, Claude Code, LM Studio, MinAgent, Cherry Studio. El comando usa `docker exec` contra el contenedor en ejecución.",
    connect_note_opencode: "Agregá un proveedor sfoltire SEPARADO y dejá intacto el proveedor ollama nativo — cambiar su baseURL rompe el descubrimiento /api/tags con UnsupportedPackageError. Las sesiones existentes conservan su proveedor viejo hasta que ejecutás /models y elegís sfoltire/<model>.",
    connect_note_openwebui: "Configuración de administración → Conexiones → OpenAI API → agregá esta URL y clave, y después seleccioná el modelo.",
    connect_proxy_url: "URL del proxy",
    connect_copy_url: "Copiar URL",
    connect_copy_json: "Copiar JSON",
    connect_copied: "{{label}} copiado al portapapeles.",
    connect_copy_failed: "Falló la copia — {{error}}",
    connect_docker_note: "sfoltire se está ejecutando dentro de Docker (contenedor `{{container}}`) — los comandos usan `docker exec -i {{container}} sfoltire mcp`. Podés fijar `SFOLTIRE_CONTAINER_NAME` si usás un alias distinto al HOSTNAME.",
    connect_runtime_failed: "No se pudo obtener la información de runtime del gateway — {{error}}; se usan valores derivados de la URL.",
    connect_skill_download: "Descargar SKILL.md",
    connect_endpoint_line: "Endpoint activo {{endpoint}}/v1 · binario {{exe}} · directorio de trabajo {{cwd}}",
    connect_endpoint_line_docker: "Endpoint activo {{endpoint}}/v1 · contenedor Docker `{{container}}` (`docker exec`)",
    range_all: "Todo",
    splitter_tip: "Arrastrá para redimensionar · Doble clic para restaurar",
    btn_reset_layout: "Restaurar diseño",
    layout_reset_ok: "Diseño restaurado a los valores por defecto.",
    msg_no_visible_text: "(sin texto visible — solo razonamiento o llamadas a herramientas)",
    st_CONTESTED: "EN DISPUTA",
    st_CONSENSUS_SUPPORTED: "CONSENSO",
    tier_tip_T0: "T0 — Afirmación sin verificar",
    tier_tip_T1: "T1 — Evidencia de observación o cita",
    tier_tip_T2: "T2 — Evidencia de ejecución / test verificable",
    tier_tip_T3: "T3 — Evidencia determinística / autoritativa",
    search_regex_label: "Regex (opcional)",
    search_expand_label: "Expandir términos (separados por coma)",
    search_empty_err: "Ingresá una consulta o una expresión regular.",
    connect_tab_http_mcp: "HTTP MCP / Claude & Codex",
    connect_note_http_mcp: "Usá el endpoint nativo Streamable HTTP MCP o los traductores directos de Anthropic (/v1/messages) y OpenAI Responses (/v1/responses).",
    connect_tab_cloud: "Cloud Upstreams (/u/<alias>/v1)",
    connect_note_cloud: "Enrutá proveedores en la nube (OpenCode, OpenRouter, Anthropic, OpenAI) a través de sfoltire para activar ReFold, EpochPolicy, Pins Vivos y registro completo en Sesiones (solo MCP expone herramientas sin proxy de chat). Las cabeceras Authorization del cliente pasan en memoria sin tocar PostgreSQL.",
    truth_include_revoked: "Incluir revocados",
    truth_include_revoked_tip: "Mostrar hechos revocados lógicamente y reemplazados con metadatos de auditoría",
    truth_detail_title: "Expediente Epistémico",
    truth_detail_close: "Cerrar",
    truth_detail_loading: "Cargando expediente…",
    truth_detail_postulated: "Qué postula (Proposición y Alcance)",
    truth_detail_witnesses: "Por qué se verificó (Testigos Deterministas)",
    truth_detail_graph: "Debate / Refutaciones / Alcance y Veredictos Cross-Family",
    truth_detail_no_witnesses: "Sin testigos deterministas adjuntos. Para promover a T3 adjuntá mem:<id>[#Lx-Ly|#json:/ptr=val], code:<id>[#Lx-Ly], file:<ruta>, event:<event_id> o count_exact:<modo>[@<scope>]:<patrón>:<N>.",
    truth_detail_no_edges: "Sin aristas argumentativas ni veredictos registrados todavía.",
    truth_detail_downgrade_label: "Motivo de degradación a CLAIMED",
    truth_detail_revoked_label: "Baja lógica auditada",
    truth_detail_entailment: "Afirmación de entailment",
    truth_detail_open_mem: "Abrir bloque",
    truth_detail_empty_value: "Valor JSON completo",
    truth_detail_cluster: "Cluster",
    truth_detail_confidence: "Confianza",
    truth_detail_falsifier: "Falsador",
    truth_detail_crux: "Comando crux",
    truth_detail_deps: "Depende de",
    truth_detail_scope: "Alcance ATMS",
    truth_detail_edges: "Aristas del Grafo",
    truth_detail_adjudications: "Veredictos Ciegos (Dual-Pass)",
    truth_detail_verified_rust: "Verificado por Rust",
    truth_detail_swap_ok: "Consistente (swap)",
    truth_detail_swap_fail: "Rechazado / sesgo",
    truth_detail_pending: "Pendiente",
    truth_detail_inspect_peer: "Inspeccionar",
    truth_detail_revoked_badge: "REVOCADO",
    confirm_revoke_verified: "¿Revocar el hecho VERIFIED_TRUE (Tier >= 2) #{{id}}?\n\nSe marcará como SUPERSEDED mediante baja lógica auditada (force=true).",
    truth_revoked_ok: "Hecho #{{id}} revocado lógicamente.",
    ctx_inspect: "Inspeccionar expediente",
    upstreams_section_title: "Upstreams adicionales (/u/<alias>/v1)",
    upstreams_section_note: "Las API keys se escriben en .env (0600, backup .env.bak) y se recargan en memoria al instante — nunca se guardan en PostgreSQL.",
    upstreams_empty: "No hay aliases adicionales configurados todavía.",
    upstreams_btn_add: "+ Agregar Upstream",
    upstreams_btn_save_alias: "Guardar alias",
    upstreams_btn_copy_env: "Copiar bloque .env",
    upstreams_key_set: "API key configurada",
    upstreams_key_none: "sin API key (passthrough)",
    upstreams_saved_ok: "Upstream /u/{{alias}}/v1 activo en memoria y guardado en .env.",
    upstreams_saved_mem_only: "Upstream /u/{{alias}}/v1 activo en memoria (.env de solo lectura — copiá el bloque .env para persistir tras reiniciar).",
    upstreams_deleted_ok: "Upstream '{{alias}}' eliminado.",
    upstreams_confirm_delete: "¿Eliminar el upstream '{{alias}}' (/u/{{alias}}/v1)?",
    upstreams_alias_label: "Alias ([a-z0-9_-]+, ej. openrouter)",
    upstreams_url_label: "Base URL OpenAI-compatible",
    upstreams_key_label: "API Key (solo .env / memoria, opcional)",
    upstreams_ctx_label: "Techo Max Context (0 = catálogo /models)",
    upstreams_model_label: "Modelo por defecto (opcional)",
    upstreams_thinking_label: "Modo thinking",
    truth_btn_copy_refute: "Copiar Prompt de Refutación",
    truth_btn_copy_refute_tip: "Copiar un prompt de auditoría de solo lectura para que otra IA/modelo verifique o refute este hecho vía MCP",
    truth_refute_prompt_intro: "Auditoría epistémica de solo lectura (NO modifiques archivos del repositorio). Verificá de forma independiente el siguiente hecho registrado en sfoltire:",
    truth_refute_prompt_steps: "Inspeccioná el código real del repositorio (usando `code_inspect`, `search_hybrid`, `count_exact` o lectura de archivos) y registrá tu hallazgo en el MCP de sfoltire:\n1. Si una evidencia determinista lo confirma: `truth_adjudicate(op=\"witness\", fact_id={{id}}, project=\"{{project}}\", witness_ref=\"file:<ruta>#Lx-Ly\" | \"code:<mem_id>\" | \"count_exact:<modo>:<patrón>:<N>\")`\n2. Si el código lo contradice o su alcance es excesivo: `truth_adjudicate(op=\"challenge\", fact_id={{id}}, project=\"{{project}}\", proposition=\"<refutación precisa>\", citations=[\"file:<ruta>#Lx-Ly\"], crux_cmd=\"<comando verificable>\")`\n3. Si ya existe disputa activa: `truth_adjudicate(op=\"dossier\", fact_id={{id}}, project=\"{{project}}\")` seguido de `truth_adjudicate(op=\"verdict\", ...)`.",
    sessions_truncated_note: "Mostrando las {{count}} sesiones más recientes (límite activo: {{limit}}).",
    sessions_btn_load_more: "Cargar más",
    version_banner_text: "sfoltire actualizado a v{{version}} (offline · local).",
    version_banner_changelog: "Ver CHANGELOG",
    version_banner_releases: "Releases",
    version_banner_dismiss: "Entendido",
    stream_phase_prefill: "prefill",
    stream_phase_thinking: "razonando",
    stream_phase_content: "respondiendo",
    stream_phase_tool_call: "tool_call",
    embed_inst_title: "Instalador Local de Embedder 1024d",
    embed_inst_sub: "Descargá e iniciá un embedder local de 1024d verificado con progreso en vivo mientras sfoltire sigue activo.",
    embed_inst_docker_title: "Servicio Embedder en Docker",
    embed_inst_docker_note: "La descarga de binarios nativos está deshabilitada dentro de Docker. sfoltire inicia al instante en modo 3 patas y activa vectores 1024d + backfill automático apenas {{url}} responde saludable.",
    embed_inst_docker_ready: "Saludable ({{model}})",
    embed_inst_docker_starting: "Iniciando / cargando modelo…",
    embed_inst_docker_disabled: "Vectores deshabilitados",
    embed_inst_btn_ext_url: "Configurar URL externa",
    embed_inst_btn_disable: "Deshabilitar vectores",
    embed_inst_btn_install: "Instalar Embedder",
    embed_inst_btn_switch: "Cambiar / Instalar Embedder",
    embed_inst_btn_change: "Cambiar / Instalar otro",
    embed_inst_btn_collapse: "Contraer",
    embed_inst_active_row: "Embedder activo: {{model}} (1024d)",
    embed_inst_in_use: "✓ En uso",
    embed_inst_btn_already_active: "✓ Ya activo en este equipo",
    embed_inst_detected_row: "Detectado en tu PC: {{model}} ({{url}})",
    embed_inst_btn_adopt: "Conectar ahora (0 MB)",
    embed_inst_adopted_toast: "Embedder local detectado conectado sin descargas adicionales.",
    embed_inst_confirm_space_switch: "Cambiar el embedder activo de {{from}} a {{to}} invalidará los vectores del espacio anterior y lanzará un re-embedding 1024d automático en segundo plano. ¿Continuar?",
    embed_inst_docker_host_hint: "Tip Docker/Podman: para autodetectar un embedder que ya corre en tu PC, asegurate de que escuche en 0.0.0.0 (no solo 127.0.0.1) o usá --network host.",
    local_llms_detected: "LLMs locales detectados en este equipo",
    local_llms_btn_use: "Usar",
    local_llms_rescan: "Re-escanear",
    local_llms_models_count: "+{{n}} más",
    local_llms_applied_toast: "Upstream actualizado a {{url}}.",
    embed_inst_btn_cancel: "Cancelar",
    embed_inst_btn_show: "Mostrar instalador de Embedder 1024d",
    embed_inst_dismiss: "Ocultar",
    embed_inst_recommended: "Recomendado",
    embed_inst_ollama_missing: "Ollama :11434 no detectado",
    embed_inst_disk_badge: "Disco libre: {{gb}} GB",
    embed_inst_low_disk: "Espacio en disco insuficiente ({{mb}} MB libres; se requieren al menos {{min}} MB).",
    embed_inst_low_ram: "Menos de 8 GB de RAM detectados ({{gb}} GB) — se recomienda Harrier Q4 (~373 MB).",
    embed_inst_state_idle: "LISTO PARA INSTALAR",
    embed_inst_state_downloading: "DESCARGANDO",
    embed_inst_state_extracting: "EXTRAYENDO",
    embed_inst_state_starting: "INICIANDO",
    embed_inst_state_ready: "ACTIVO",
    embed_inst_state_error: "ERROR",
    embed_inst_state_canceled: "CANCELADO",
    embed_inst_ready_toast: "Embedder local 1024d activo; backfill en segundo plano iniciado.",
    embed_inst_canceled_toast: "Descarga cancelada y archivos .part eliminados.",
    embed_inst_disabled_toast: "Embedder vectorial deshabilitado (búsqueda léxica + AST de 3 patas activa).",
    embed_inst_open_settings: "Abrir Configuración",
  },
  en: {
    tagline: "context gateway · 4-leg hybrid RAG · multi-agent blackboard",
    project_label: "KB",
    btn_settings: "Settings",
    btn_connect: "Connect Clients",
    btn_selfcheck: "Self-Check",
    btn_report: "Report",
    auto_label: "Auto",
    tab_sessions: "Sessions",
    nav_toggle: "Collapse / expand sidebar",
    kb_picker_tip: "Active Knowledge Base (project namespace)",
    lang_tip: "Interface language",
    btn_selfcheck_tip: "Non-destructive live self-check of PostgreSQL HNSW, CPU embedder, upstream LLM and 4-way RRF search",
    btn_report_tip: "Download a Markdown report with DB stats, active flags, per-session savings and the Truth Ledger",
    btn_settings_tip: "Upstream/embedder URLs, language, date format and ReFold parameters",
    btn_connect_tip: "Proxy URL plus copy-ready JSON (MCP, OpenCode, Open WebUI) and the SKILL.md download",
    policies_label: "Policies",
    theme_to_light: "Light",
    theme_to_dark: "Dark",
    kv_safe: "KV-safe (<{{pct}}%)",
    kv_safe_tip: "No folds and peak context below the {{pct}}% watermark: the prefix (KV cache) is preserved intact, so there are no savings to show.",
    about_title: "About sfoltire",
    about_version: "Version",
    about_stack: "Runtime stack",
    client_drop_tip: "Client-side prompt drop (sfoltire did not fold anything on this turn)",
    compaction_tip: "sfoltire compaction (>=10% drop while folding was active)",
    col_updated_tip: "Last activity timestamp of the session (Click to sort)",
    col_model_tip: "LLM model identifier sent by the client (Click to sort)",
    col_msgs_tip: "Total messages recorded in this session (Click to sort)",
    col_ctx_tip: "Active prompt tokens vs backend context ceiling, plus real sfoltire compactions (Click to sort)",
    col_cache_tip: "Average KV prefix cache hit percentage across turns — higher means faster prefill (Click to sort)",
    col_folded_tip: "Unique large blocks folded into PostgreSQL episodic memory by ReFold (Click to sort)",
    col_saved_tip: "Estimated prompt tokens saved via folding/compression (Click to sort)",
    col_toks_tip: "Average generation speed in output tokens per second (Click to sort)",
    col_ttft_tip: "Time To First Token — latency from request start until first generated token arrives (Click to sort)",
    job_open_session_tip: "Click to jump to live session",
    job_open_kb_tip: "Click to jump to project blocks",
    tab_search: "4-Leg Search",
    tab_truth: "Blackboard & Pins",
    tab_kbs: "Knowledge Bases",
    tab_compare: "Comparator",
    tab_graph: "Graph",
    tab_system: "System & CPU",
    sessions_title: "Sessions",
    btn_clear_sessions: "Clear",
    btn_clear_view: "Clear",
    btn_refresh: "Refresh",
    messages_title: "Messages",
    role_all: "All",
    only_pruned: "Only pruned",
    recent_blocks_title: "Recent blocks",
    btn_reindex: "Re-index Project",
    search_query_label: "Query (code, symbol, or natural language)",
    global_search_label: "Global cross-KB (*)",
    exclude_folds_label: "Hide session scratchpads (think/tool)",
    btn_search: "Search",
    truth_title: "Multi-Agent Epistemic Blackboard & Live Pins",
    btn_filter: "Filter",
    report_fact_title: "Report Fact / Inject Live Prompt Pin",
    btn_preset_pin: "+ Live Prompt Pin",
    pin_hint:
      "Tip: Use predicate \"pin\" or \"live_*\" with VERIFIED_TRUE to inject live corrections or watchdog data at the prompt tail (0% KV-cache invalidation).",
    btn_save_fact: "Save Fact / Pin",
    kbs_title: "Knowledge Bases (4-Leg Hybrid RAG)",
    btn_reset_db: "Reset Entire DB",
    kb_new_title: "+ New / Import KB",
    kb_index_now: "Index folder root_path now",
    kb_activate_now: "Activate Proxy/MCP default",
    btn_create_kb: "Create / Import KB",
    compare_title: "Side-by-Side KB & Session Pruned Comparator",
    btn_compare: "Compare",
    graph_title: "4th-Leg PPR Knowledge Graph Inspector",
    btn_build_doc_graph: "Build Doc/Session Graph",
    btn_rebuild_ast: "Re-index AST + Graph",
    graph_hubs_title: "Top Connected Nodes (Hubs)",
    graph_edges_title: "Sample Edges (src → dst)",
    system_title: "Live System Activity, CPU Embedder & Services",
    btn_reembed_all: "Upgrade / Embed All (1024d)",
    embed_queues_title: "Embedding Queues & 1024d Coverage by KB",
    jobs_title: "In-Flight LLM Streams & Background Jobs",
    idle: "Idle",
    working: "Working",
    select_session: "Select a session.",
    no_sessions: "No sessions for this project.",
    no_blocks: "No blocks for this project.",
    no_facts: "No facts for this filter.",
    settings_modal_title: "Settings (LAN / Windows / UI / ReFold)",
    kpi_verified: "VERIFIED_TRUE",
    kpi_verified_sub: "Active live truths ({{pins}} tail pins)",
    kpi_claimed: "CLAIMED",
    kpi_claimed_sub: "{{contested}} contested · {{consensus}} T1 consensus",
    kpi_stale: "STALE / SUPERSEDED",
    kpi_stale_sub: "Auto-invalidated on file edit / update",
    kpi_falsified: "FALSIFIED",
    kpi_falsified_sub: "Refuted tombstones",
    kpi_agents: "AGENTS / MODELS",
    kpi_agents_sub: "{{cross}} cross-agent verifications",
    st_VERIFIED_TRUE: "VERIFIED_TRUE",
    st_CLAIMED: "CLAIMED",
    st_STALE: "STALE",
    st_SUPERSEDED: "SUPERSEDED",
    st_FALSIFIED: "FALSIFIED",
    ctx_open: "View / Open",
    ctx_copy: "Copy",
    ctx_cut: "Cut",
    ctx_paste: "Paste",
    ctx_select_all: "Select all",
    ctx_clear_field: "Clear field",
    ctx_delete: "Delete",
    watermark: "watermark",
    btn_test: "Test",
    btn_testing: "Testing…",
    probe_ok: "OK — {{model}}",
    probe_unreachable: "UNREACHABLE — check the URL, the service and any firewall",
    probe_failed: "Probe failed — {{error}}",
    probe_model_missing: "(model not reported)",
    probe_ctx: "ctx: {{ctx}}",
    probe_ctx_mismatch: "Warning: Max Context Override ({{override}}) exceeds the detected context ({{detected}}) — the runtime will drop anything beyond the real window.",
    settings_db_note: "Settings saved here are stored in PostgreSQL and override .env.",
    settings_hysteresis_error: "Inverted hysteresis: target_low_pct must be lower than activate_pct (when both are greater than 0).",
    connect_modal_title: "Connect Clients & MCP",
    connect_flow_hint: "Client → sfoltire {{endpoint}} → Ollama / LM Studio / llama.cpp",
    connect_tab_mcp: "MCP Clients (mcpServers)",
    connect_tab_opencode: "OpenCode",
    connect_tab_openwebui: "Open WebUI",
    connect_note_mcp_native: "Merge into the client's MCP JSON — Cline, Roo Code, Claude Code, LM Studio, MinAgent, Cherry Studio. `cwd` pins the working directory so `sfoltire mcp` finds the same .env.",
    connect_note_mcp_docker: "Merge into the client's MCP JSON — Cline, Roo Code, Claude Code, LM Studio, MinAgent, Cherry Studio. The command uses `docker exec` against the running container.",
    connect_note_opencode: "Add a SEPARATE sfoltire provider and leave the native ollama provider untouched — changing its baseURL breaks /api/tags discovery with UnsupportedPackageError. Existing sessions keep their old provider until you run /models and pick sfoltire/<model>.",
    connect_note_openwebui: "Admin Settings → Connections → OpenAI API → add this URL and key, then select the model.",
    connect_proxy_url: "Proxy URL",
    connect_copy_url: "Copy URL",
    connect_copy_json: "Copy JSON",
    connect_copied: "{{label}} copied to clipboard.",
    connect_copy_failed: "Copy failed — {{error}}",
    connect_docker_note: "sfoltire is running inside Docker (container `{{container}}`) — commands use `docker exec -i {{container}} sfoltire mcp`. Set `SFOLTIRE_CONTAINER_NAME` if your container name differs from HOSTNAME.",
    connect_runtime_failed: "Could not load runtime info from the gateway — {{error}}; falling back to URL-derived values.",
    connect_skill_download: "Download SKILL.md",
    connect_endpoint_line: "Active endpoint {{endpoint}}/v1 · binary {{exe}} · working directory {{cwd}}",
    connect_endpoint_line_docker: "Active endpoint {{endpoint}}/v1 · Docker container `{{container}}` (`docker exec`)",
    range_all: "All",
    splitter_tip: "Drag to resize · Double-click to reset",
    btn_reset_layout: "Reset Layout",
    layout_reset_ok: "Layout reset to defaults.",
    msg_no_visible_text: "(no visible text — reasoning or tool calls only)",
    st_CONTESTED: "CONTESTED",
    st_CONSENSUS_SUPPORTED: "CONSENSUS",
    tier_tip_T0: "T0 — Unverified claim",
    tier_tip_T1: "T1 — Observation or citation evidence",
    tier_tip_T2: "T2 — Verifiable execution / test evidence",
    tier_tip_T3: "T3 — Deterministic / authoritative evidence",
    search_regex_label: "Regex (optional)",
    search_expand_label: "Expand terms (comma separated)",
    search_empty_err: "Enter a query or a regex pattern.",
    connect_tab_http_mcp: "HTTP MCP / Claude & Codex",
    connect_note_http_mcp: "Use the native Streamable HTTP MCP endpoint or the direct Anthropic (/v1/messages) and OpenAI Responses (/v1/responses) protocol translators.",
    connect_tab_cloud: "Cloud Upstreams (/u/<alias>/v1)",
    connect_note_cloud: "Route cloud providers (OpenCode, OpenRouter, Anthropic, OpenAI) through sfoltire to unlock ReFold, EpochPolicy prompt-cache savings, Live Pins, and full session logging in Sessions (MCP alone only exposes tools). Client Authorization headers pass through in-memory without ever touching PostgreSQL.",
    truth_include_revoked: "Include revoked",
    truth_include_revoked_tip: "Show soft-revoked and superseded facts with audit metadata",
    truth_detail_title: "Epistemic Dossier",
    truth_detail_close: "Close",
    truth_detail_loading: "Loading dossier…",
    truth_detail_postulated: "What is Postulated (Proposition & Scope)",
    truth_detail_witnesses: "Why it was Verified (Deterministic Witnesses)",
    truth_detail_graph: "Argumentation Graph & Cross-Family Verdicts",
    truth_detail_no_witnesses: "No deterministic witnesses attached. Promote to T3 using mem:<id>[#Lx-Ly|#json:/ptr=val], code:<id>[#Lx-Ly], file:<path>, event:<event_id>, or count_exact:<mode>[@<scope>]:<pattern>:<N>.",
    truth_detail_no_edges: "No argumentation edges or dual-pass verdicts recorded yet.",
    truth_detail_downgrade_label: "Downgrade reason (VERIFIED_TRUE -> CLAIMED)",
    truth_detail_revoked_label: "Audited soft-revocation",
    truth_detail_entailment: "Entailment claim",
    truth_detail_open_mem: "Open block",
    truth_detail_empty_value: "Full JSON value",
    truth_detail_cluster: "Cluster",
    truth_detail_confidence: "Confidence",
    truth_detail_falsifier: "Falsifier",
    truth_detail_crux: "Crux command",
    truth_detail_deps: "Depends on",
    truth_detail_scope: "ATMS Scope",
    truth_detail_edges: "Graph Edges",
    truth_detail_adjudications: "Blind Dual-Pass Verdicts",
    truth_detail_verified_rust: "Verified by Rust",
    truth_detail_swap_ok: "Swap-consistent",
    truth_detail_swap_fail: "Rejected / bias",
    truth_detail_pending: "Pending",
    truth_detail_inspect_peer: "Inspect",
    truth_detail_revoked_badge: "REVOKED",
    confirm_revoke_verified: "Revoke active VERIFIED_TRUE (Tier >= 2) fact #{{id}}?\n\nIt will be marked SUPERSEDED via audited soft-revocation (force=true).",
    truth_revoked_ok: "Fact #{{id}} soft-revoked.",
    ctx_inspect: "Inspect dossier",
    upstreams_section_title: "Additional Upstreams (/u/<alias>/v1)",
    upstreams_section_note: "API keys are written atomically to .env (0600, .env.bak backup) and hot-reloaded in memory — never stored in PostgreSQL.",
    upstreams_empty: "No additional upstream aliases configured yet.",
    upstreams_btn_add: "+ Add Upstream",
    upstreams_btn_save_alias: "Save alias",
    upstreams_btn_copy_env: "Copy .env block",
    upstreams_key_set: "API key configured",
    upstreams_key_none: "no API key (passthrough)",
    upstreams_saved_ok: "Upstream /u/{{alias}}/v1 hot-reloaded and saved to .env.",
    upstreams_saved_mem_only: "Upstream /u/{{alias}}/v1 hot-reloaded in memory (.env not writable — copy the .env block to persist across restarts).",
    upstreams_deleted_ok: "Upstream '{{alias}}' deleted.",
    upstreams_confirm_delete: "Delete upstream '{{alias}}' (/u/{{alias}}/v1)?",
    upstreams_alias_label: "Alias ([a-z0-9_-]+, e.g. openrouter)",
    upstreams_url_label: "OpenAI-compatible Base URL",
    upstreams_key_label: "API Key (.env / in-memory only, optional)",
    upstreams_ctx_label: "Max Context Ceiling (0 = /models catalog)",
    upstreams_model_label: "Default model (optional)",
    upstreams_thinking_label: "Thinking mode",
    truth_btn_copy_refute: "Copy Refutation Prompt",
    truth_btn_copy_refute_tip: "Copy a concise read-only audit prompt instructing another AI/model to inspect the repo and submit truth_adjudicate via MCP",
    truth_refute_prompt_intro: "Read-only epistemic audit (do NOT edit repository files). Independently verify or refute the following sfoltire Truth Ledger claim:",
    truth_refute_prompt_steps: "Inspect the actual repository (using `code_inspect`, `search_hybrid`, `count_exact`, or read-only file reads) and submit your finding via sfoltire MCP:\n1. If confirmed by deterministic code/data: `truth_adjudicate(op=\"witness\", fact_id={{id}}, project=\"{{project}}\", witness_ref=\"file:<path>#Lx-Ly\" | \"code:<mem_id>\" | \"count_exact:<mode>:<pattern>:<N>\")`\n2. If contradicted or over-broad in scope: `truth_adjudicate(op=\"challenge\", fact_id={{id}}, project=\"{{project}}\", proposition=\"<precise counter-claim>\", citations=[\"file:<path>#Lx-Ly\"], crux_cmd=\"<verifiable command>\")`\n3. If an active dispute exists: `truth_adjudicate(op=\"dossier\", fact_id={{id}}, project=\"{{project}}\")` then `truth_adjudicate(op=\"verdict\", ...)`.",
    sessions_truncated_note: "Showing the {{count}} most recent sessions (active limit: {{limit}}).",
    sessions_btn_load_more: "Load more",
    version_banner_text: "sfoltire updated to v{{version}} (offline · local).",
    version_banner_changelog: "View CHANGELOG",
    version_banner_releases: "Releases",
    version_banner_dismiss: "Dismiss",
    stream_phase_prefill: "prefill",
    stream_phase_thinking: "thinking",
    stream_phase_content: "content",
    stream_phase_tool_call: "tool_call",
    embed_inst_title: "Local 1024d Embedder Installer",
    embed_inst_sub: "Download and launch an allowlisted local 1024d embedder with live progress while sfoltire stays online.",
    embed_inst_docker_title: "Docker Embedder Service",
    embed_inst_docker_note: "Native binary downloads are disabled inside Docker. sfoltire starts immediately in 3-leg mode and activates 1024d vectors + auto-backfill as soon as {{url}} becomes healthy.",
    embed_inst_docker_ready: "Healthy ({{model}})",
    embed_inst_docker_starting: "Starting / loading weights…",
    embed_inst_docker_disabled: "Vectors disabled",
    embed_inst_btn_ext_url: "Configure External URL",
    embed_inst_btn_disable: "Disable Vectors",
    embed_inst_btn_install: "Install Embedder",
    embed_inst_btn_switch: "Switch / Install Embedder",
    embed_inst_btn_change: "Change / Install another",
    embed_inst_btn_collapse: "Collapse",
    embed_inst_active_row: "Active embedder: {{model}} (1024d)",
    embed_inst_in_use: "✓ Active",
    embed_inst_btn_already_active: "✓ Already active on this PC",
    embed_inst_detected_row: "Detected on your PC: {{model}} ({{url}})",
    embed_inst_btn_adopt: "Connect now (0 MB)",
    embed_inst_adopted_toast: "Connected detected local embedder with zero extra downloads.",
    embed_inst_confirm_space_switch: "Switching the active embedder from {{from}} to {{to}} will invalidate previous-space vectors and trigger an automatic background 1024d re-embed. Continue?",
    embed_inst_docker_host_hint: "Docker/Podman tip: to auto-detect an embedder already running on your host PC, bind it to 0.0.0.0 (not 127.0.0.1 only) or run with --network host.",
    local_llms_detected: "Local LLMs detected on this machine",
    local_llms_btn_use: "Use",
    local_llms_rescan: "Rescan",
    local_llms_models_count: "+{{n}} more",
    local_llms_applied_toast: "Upstream switched to {{url}}.",
    embed_inst_btn_cancel: "Cancel",
    embed_inst_btn_show: "Show 1024d Embedder Installer",
    embed_inst_dismiss: "Dismiss",
    embed_inst_recommended: "Recommended",
    embed_inst_ollama_missing: "Ollama :11434 not detected",
    embed_inst_disk_badge: "Free disk: {{gb}} GB",
    embed_inst_low_disk: "Insufficient free disk space ({{mb}} MB available; at least {{min}} MB required).",
    embed_inst_low_ram: "Less than 8 GB RAM detected ({{gb}} GB) — Harrier Q4 (~373 MB) is recommended.",
    embed_inst_state_idle: "IDLE",
    embed_inst_state_downloading: "DOWNLOADING",
    embed_inst_state_extracting: "EXTRACTING",
    embed_inst_state_starting: "STARTING",
    embed_inst_state_ready: "READY",
    embed_inst_state_error: "ERROR",
    embed_inst_state_canceled: "CANCELED",
    embed_inst_ready_toast: "Local 1024d embedder is active; background backfill triggered.",
    embed_inst_canceled_toast: "Embedder download canceled and partial .part files removed.",
    embed_inst_disabled_toast: "Vector embedder disabled (3-leg lexical + AST search remains active).",
    embed_inst_open_settings: "Open Settings",
  },
  pt: {
    tagline: "gateway de contexto · RAG híbrido de 4 pernas · quadro multi-agente",
    project_label: "KB",
    btn_settings: "Configurações",
    btn_connect: "Conectar clientes",
    btn_selfcheck: "Auto-Check",
    btn_report: "Relatório",
    auto_label: "Auto",
    tab_sessions: "Sessões",
    nav_toggle: "Recolher / expandir barra lateral",
    kb_picker_tip: "Base de conhecimento ativa (namespace do projeto)",
    lang_tip: "Idioma da interface",
    btn_selfcheck_tip: "Auto-verificação ao vivo não destrutiva do PostgreSQL HNSW, embedder CPU, LLM upstream e busca RRF de 4 vias",
    btn_report_tip: "Baixar um relatório Markdown com estatísticas do banco, flags ativos, economia por sessão e Ledger da Verdade",
    btn_settings_tip: "URLs de upstream/embedder, idioma, formato de data e parâmetros do ReFold",
    btn_connect_tip: "URL do proxy e JSON pronto para copiar (MCP, OpenCode, Open WebUI) mais download do SKILL.md",
    policies_label: "Políticas",
    theme_to_light: "Claro",
    theme_to_dark: "Escuro",
    kv_safe: "KV-safe (<{{pct}}%)",
    kv_safe_tip: "Sem dobras e pico de contexto abaixo da marca d'água de {{pct}}%: o prefixo (cache KV) é preservado intacto, sem economia a exibir.",
    about_title: "Sobre o sfoltire",
    about_version: "Versão",
    about_stack: "Stack em execução",
    client_drop_tip: "Queda de prompt no cliente (o sfoltire não dobrou nada neste turno)",
    compaction_tip: "Compactação do sfoltire (queda >=10% com dobra ativa)",
    col_updated_tip: "Data e hora da última atividade da sessão (Clique para ordenar)",
    col_model_tip: "Identificador do modelo LLM enviado pelo cliente (Clique para ordenar)",
    col_msgs_tip: "Total de mensagens registradas nesta sessão (Clique para ordenar)",
    col_ctx_tip: "Tokens de prompt ativos vs teto de contexto do backend e compactações reais do sfoltire (Clique para ordenar)",
    col_cache_tip: "Percentual médio de acerto de cache KV de prefixo — maior valor significa prefill mais rápido (Clique para ordenar)",
    col_folded_tip: "Blocos grandes únicos dobrados na memória episódica do PostgreSQL pelo ReFold (Clique para ordenar)",
    col_saved_tip: "Tokens estimados de prompt economizados via dobra/compressão (Clique para ordenar)",
    col_toks_tip: "Velocidade média de geração em tokens de saída por segundo (Clique para ordenar)",
    col_ttft_tip: "Time To First Token — latência do início da requisição até o primeiro token gerado (Clique para ordenar)",
    job_open_session_tip: "Clique para abrir a sessão ao vivo",
    job_open_kb_tip: "Clique para abrir os blocos do projeto",
    tab_search: "Busca 4-Pernas",
    tab_truth: "Quadro e Pins",
    tab_kbs: "Knowledge Bases",
    tab_compare: "Comparador",
    tab_graph: "Grafo",
    tab_system: "Sistema e CPU",
    sessions_title: "Sessões",
    btn_clear_sessions: "Limpar",
    btn_clear_view: "Limpar",
    btn_refresh: "Atualizar",
    messages_title: "Mensagens",
    role_all: "Todos",
    only_pruned: "Somente dobrados",
    recent_blocks_title: "Blocos recentes",
    btn_reindex: "Reindexar Projeto",
    search_query_label: "Consulta (código, símbolo ou linguagem natural)",
    global_search_label: "Global multi-KB (*)",
    exclude_folds_label: "Ocultar rascunhos de sessão (think/tool)",
    btn_search: "Buscar",
    truth_title: "Quadro Epistêmico Multi-Agente e Pins Vivos",
    btn_filter: "Filtrar",
    report_fact_title: "Registrar Fato / Injetar Pin Vivo no Prompt",
    btn_preset_pin: "+ Pin Vivo no Prompt",
    pin_hint: "Dica: Use o predicado \"pin\" ou \"live_*\" com VERIFIED_TRUE para injetar correções vivas no final do prompt (0% de invalidação do cache KV).",
    btn_save_fact: "Salvar Fato / Pin",
    kbs_title: "Knowledge Bases (RAG Híbrido de 4 Pernas)",
    btn_reset_db: "Resetar Banco",
    kb_new_title: "+ Nova / Importar KB",
    kb_index_now: "Indexar pasta root_path agora",
    kb_activate_now: "Ativar padrão Proxy/MCP",
    btn_create_kb: "Criar / Importar KB",
    compare_title: "Comparador Lado a Lado de KBs e Blocos Dobrados",
    btn_compare: "Comparar",
    graph_title: "Inspetor do Grafo de Conhecimento (4.ª Perna PPR)",
    btn_build_doc_graph: "Construir Grafo Docs/Sessão",
    btn_rebuild_ast: "Reindexar AST + Grafo",
    graph_hubs_title: "Nós Mais Conectados (Hubs)",
    graph_edges_title: "Amostra de Arestas (origem → destino)",
    system_title: "Atividade ao Vivo, CPU Embedder e Serviços",
    btn_reembed_all: "Atualizar / Gerar Todos Embeddings (1024d)",
    embed_queues_title: "Filas de Embedding e Cobertura 1024d por KB",
    jobs_title: "Streams LLM em Voo e Tarefas em Background",
    idle: "Ocioso",
    working: "Trabalhando",
    select_session: "Selecione uma sessão.",
    no_sessions: "Não há sessões para este projeto.",
    no_blocks: "Não há blocos para este projeto.",
    no_facts: "Não há fatos para este filtro.",
    settings_modal_title: "Configurações (LAN / Windows / UI / ReFold)",
    kpi_verified: "VERIFICADOS",
    kpi_verified_sub: "Verdades ativas ({{pins}} pins na cauda)",
    kpi_claimed: "HIPÓTESES (CLAIMED)",
    kpi_claimed_sub: "{{contested}} em disputa · {{consensus}} consenso T1",
    kpi_stale: "OBSOLETOS / SUBSTITUÍDOS",
    kpi_stale_sub: "Invalidados automaticamente ao editar arquivo",
    kpi_falsified: "REFUTADOS (FALSIFIED)",
    kpi_falsified_sub: "Registros refutados",
    kpi_agents: "AGENTES / MODELOS",
    kpi_agents_sub: "{{cross}} verificações entre agentes",
    st_VERIFIED_TRUE: "VERIFICADO",
    st_CLAIMED: "HIPÓTESE",
    st_STALE: "OBSOLETO",
    st_SUPERSEDED: "SUBSTITUÍDO",
    st_FALSIFIED: "REFUTADO",
    ctx_open: "Ver / Abrir",
    ctx_copy: "Copiar",
    ctx_cut: "Cortar",
    ctx_paste: "Colar",
    ctx_select_all: "Selecionar tudo",
    ctx_clear_field: "Limpar campo",
    ctx_delete: "Excluir",
    watermark: "marca d'água",
    btn_test: "Testar",
    btn_testing: "Testando…",
    probe_ok: "OK — {{model}}",
    probe_unreachable: "INACESSÍVEL — verifique a URL, o serviço e o firewall",
    probe_failed: "Falha na sonda — {{error}}",
    probe_model_missing: "(modelo não informado)",
    probe_ctx: "ctx: {{ctx}}",
    probe_ctx_mismatch: "Aviso: Max Context Override ({{override}}) excede o contexto detectado ({{detected}}) — o runtime descartará o que ultrapassar a janela real.",
    settings_db_note: "As configurações salvas aqui ficam no PostgreSQL e sobrescrevem o .env.",
    settings_hysteresis_error: "Histerese invertida: target_low_pct deve ser menor que activate_pct (quando ambos forem maiores que 0).",
    connect_modal_title: "Conectar Clientes e MCP",
    connect_flow_hint: "Cliente → sfoltire {{endpoint}} → Ollama / LM Studio / llama.cpp",
    connect_tab_mcp: "Clientes MCP (mcpServers)",
    connect_tab_opencode: "OpenCode",
    connect_tab_openwebui: "Open WebUI",
    connect_note_mcp_native: "Mescle no JSON MCP do cliente — Cline, Roo Code, Claude Code, LM Studio, MinAgent, Cherry Studio. `cwd` fixa o diretório de trabalho para que `sfoltire mcp` encontre o mesmo .env.",
    connect_note_mcp_docker: "Mescle no JSON MCP do cliente — Cline, Roo Code, Claude Code, LM Studio, MinAgent, Cherry Studio. O comando usa `docker exec` contra o contêiner em execução.",
    connect_note_opencode: "Adicione um provedor sfoltire SEPARADO e mantenha o provedor ollama nativo intacto — alterar seu baseURL quebra a descoberta /api/tags com UnsupportedPackageError.",
    connect_note_openwebui: "Configurações de Admin → Conexões → OpenAI API → adicione esta URL e chave, depois selecione o modelo.",
    connect_proxy_url: "URL do Proxy",
    connect_copy_url: "Copiar URL",
    connect_copy_json: "Copiar JSON",
    connect_copied: "{{label}} copiado para a área de transferência.",
    connect_copy_failed: "Falha ao copiar — {{error}}",
    connect_docker_note: "O sfoltire está rodando no Docker (contêiner `{{container}}`) — os comandos usam `docker exec -i {{container}} sfoltire mcp`. Defina `SFOLTIRE_CONTAINER_NAME` se o nome diferir do HOSTNAME.",
    connect_runtime_failed: "Não foi possível obter informações de runtime do gateway — {{error}}; usando valores derivados da URL.",
    connect_skill_download: "Baixar SKILL.md",
    connect_endpoint_line: "Endpoint ativo {{endpoint}}/v1 · binário {{exe}} · diretório de trabalho {{cwd}}",
    connect_endpoint_line_docker: "Endpoint ativo {{endpoint}}/v1 · contêiner Docker `{{container}}` (`docker exec`)",
    range_all: "Tudo",
    splitter_tip: "Arraste para redimensionar · Clique duplo para restaurar",
    btn_reset_layout: "Restaurar layout",
    layout_reset_ok: "Layout restaurado para o padrão.",
    msg_no_visible_text: "(sem texto visível — apenas raciocínio ou chamadas de ferramentas)",
    st_CONTESTED: "EM DISPUTA",
    st_CONSENSUS_SUPPORTED: "CONSENSO",
    tier_tip_T0: "T0 — Afirmação não verificada",
    tier_tip_T1: "T1 — Evidência de observação ou citação",
    tier_tip_T2: "T2 — Evidência verificável de execução / teste",
    tier_tip_T3: "T3 — Evidência determinística / autoritativa",
    search_regex_label: "Regex (opcional)",
    search_expand_label: "Expandir termos (separados por vírgula)",
    search_empty_err: "Digite uma consulta ou expressão regular.",
    connect_tab_http_mcp: "HTTP MCP / Claude & Codex",
    connect_note_http_mcp: "Use o endpoint nativo Streamable HTTP MCP ou os tradutores diretos Anthropic (/v1/messages) e OpenAI Responses (/v1/responses).",
    connect_tab_cloud: "Cloud Upstreams (/u/<alias>/v1)",
    connect_note_cloud: "Roteie provedores na nuvem (OpenCode, OpenRouter, Anthropic, OpenAI) pelo sfoltire para ativar ReFold, EpochPolicy, Pins Vivos e registro completo em Sessões. Cabeçalhos Authorization passam apenas em memória sem tocar no PostgreSQL.",
    truth_include_revoked: "Incluir revogados",
    truth_include_revoked_tip: "Mostrar fatos revogados logicamente e substituídos com metadados de auditoria",
    truth_detail_title: "Dossiê Epistêmico",
    truth_detail_close: "Fechar",
    truth_detail_loading: "Carregando dossiê…",
    truth_detail_postulated: "O que é postulado (Proposição e Escopo)",
    truth_detail_witnesses: "Por que foi verificado (Testemunhas Determinísticas)",
    truth_detail_graph: "Grafo Argumentativo e Vereditos Cross-Family",
    truth_detail_no_witnesses: "Sem testemunhas determinísticas anexadas. Promova a T3 usando mem:<id>[#Lx-Ly|#json:/ptr=val], code:<id>[#Lx-Ly], file:<caminho>, event:<event_id> ou count_exact:<modo>[@<escopo>]:<padrão>:<N>.",
    truth_detail_no_edges: "Sem arestas argumentativas ou vereditos registrados ainda.",
    truth_detail_downgrade_label: "Motivo de rebaixamento para CLAIMED",
    truth_detail_revoked_label: "Revogação lógica auditada",
    truth_detail_entailment: "Declaração de implicação",
    truth_detail_open_mem: "Abrir bloco",
    truth_detail_empty_value: "Valor JSON completo",
    truth_detail_cluster: "Cluster",
    truth_detail_confidence: "Confiança",
    truth_detail_falsifier: "Falsificador",
    truth_detail_crux: "Comando crux",
    truth_detail_deps: "Depende de",
    truth_detail_scope: "Escopo ATMS",
    truth_detail_edges: "Arestas do Grafo",
    truth_detail_adjudications: "Vereditos Cegos (Dual-Pass)",
    truth_detail_verified_rust: "Verificado pelo Rust",
    truth_detail_swap_ok: "Consistente (swap)",
    truth_detail_swap_fail: "Rejeitado / viés",
    truth_detail_pending: "Pendente",
    truth_detail_inspect_peer: "Inspecionar",
    truth_detail_revoked_badge: "REVOGADO",
    confirm_revoke_verified: "Revogar o fato ativo VERIFIED_TRUE (Tier >= 2) #{{id}}?\n\nSerá marcado como SUPERSEDED por revogação lógica auditada (force=true).",
    truth_revoked_ok: "Fato #{{id}} revogado logicamente.",
    ctx_inspect: "Inspecionar dossiê",
    upstreams_section_title: "Upstreams Adicionais (/u/<alias>/v1)",
    upstreams_section_note: "As API keys são gravadas atomicamente no .env (0600, backup .env.bak) e recarregadas em memória — nunca são salvas no PostgreSQL.",
    upstreams_empty: "Nenhum alias adicional configurado ainda.",
    upstreams_btn_add: "+ Adicionar Upstream",
    upstreams_btn_save_alias: "Salvar alias",
    upstreams_btn_copy_env: "Copiar bloco .env",
    upstreams_key_set: "API key configurada",
    upstreams_key_none: "sem API key (passthrough)",
    upstreams_saved_ok: "Upstream /u/{{alias}}/v1 recarregado em memória e salvo no .env.",
    upstreams_saved_mem_only: "Upstream /u/{{alias}}/v1 ativo em memória (.env somente leitura — copie o bloco .env para persistir após reiniciar).",
    upstreams_deleted_ok: "Upstream '{{alias}}' removido.",
    upstreams_confirm_delete: "Excluir o upstream '{{alias}}' (/u/{{alias}}/v1)?",
    upstreams_alias_label: "Alias ([a-z0-9_-]+, ex. openrouter)",
    upstreams_url_label: "Base URL compatível com OpenAI",
    upstreams_key_label: "API Key (somente .env / memória, opcional)",
    upstreams_ctx_label: "Teto Max Context (0 = catálogo /models)",
    upstreams_model_label: "Modelo padrão (opcional)",
    upstreams_thinking_label: "Modo thinking",
    truth_btn_copy_refute: "Copiar Prompt de Refutação",
    truth_btn_copy_refute_tip: "Copiar um prompt de auditoria somente leitura para outra IA/modelo inspecionar o repositório e enviar truth_adjudicate via MCP",
    truth_refute_prompt_intro: "Auditoria epistêmica somente leitura (NÃO edite arquivos do repositório). Verifique ou refute de forma independente o seguinte fato no sfoltire:",
    truth_refute_prompt_steps: "Inspecione o repositório real (usando `code_inspect`, `search_hybrid`, `count_exact` ou leitura de arquivos) e registre sua conclusão via MCP do sfoltire:\n1. Se confirmado por evidência determinística: `truth_adjudicate(op=\"witness\", fact_id={{id}}, project=\"{{project}}\", witness_ref=\"file:<caminho>#Lx-Ly\" | \"code:<mem_id>\" | \"count_exact:<modo>:<padrão>:<N>\")`\n2. Se contradito ou com escopo excessivo: `truth_adjudicate(op=\"challenge\", fact_id={{id}}, project=\"{{project}}\", proposition=\"<contra-afirmação precisa>\", citations=[\"file:<caminho>#Lx-Ly\"], crux_cmd=\"<comando verificável>\")`\n3. Se já houver disputa ativa: `truth_adjudicate(op=\"dossier\", fact_id={{id}}, project=\"{{project}}\")` seguido de `truth_adjudicate(op=\"verdict\", ...)`.",
    sessions_truncated_note: "Exibindo as {{count}} sessões mais recentes (limite ativo: {{limit}}).",
    sessions_btn_load_more: "Carregar mais",
    version_banner_text: "sfoltire atualizado para v{{version}} (offline · local).",
    version_banner_changelog: "Ver CHANGELOG",
    version_banner_releases: "Releases",
    version_banner_dismiss: "Dispensar",
    stream_phase_prefill: "prefill",
    stream_phase_thinking: "pensando",
    stream_phase_content: "respondendo",
    stream_phase_tool_call: "tool_call",
    embed_inst_title: "Instalador Local de Embedder 1024d",
    embed_inst_sub: "Baixe e inicie um embedder local de 1024d permitido com progresso ao vivo enquanto o sfoltire continua ativo.",
    embed_inst_docker_title: "Serviço Embedder no Docker",
    embed_inst_docker_note: "Downloads de binários nativos ficam desativados dentro do Docker. O sfoltire inicia imediatamente no modo 3 pernas e ativa vetores 1024d + backfill automático assim que {{url}} ficar saudável.",
    embed_inst_docker_ready: "Saudável ({{model}})",
    embed_inst_docker_starting: "Iniciando / carregando modelo…",
    embed_inst_docker_disabled: "Vetores desativados",
    embed_inst_btn_ext_url: "Configurar URL externa",
    embed_inst_btn_disable: "Desativar vetores",
    embed_inst_btn_install: "Instalar Embedder",
    embed_inst_btn_switch: "Trocar / Instalar Embedder",
    embed_inst_btn_change: "Alterar / Instalar outro",
    embed_inst_btn_collapse: "Recolher",
    embed_inst_active_row: "Embedder ativo: {{model}} (1024d)",
    embed_inst_in_use: "✓ Em uso",
    embed_inst_btn_already_active: "✓ Já ativo neste PC",
    embed_inst_detected_row: "Detectado no seu PC: {{model}} ({{url}})",
    embed_inst_btn_adopt: "Conectar agora (0 MB)",
    embed_inst_adopted_toast: "Embedder local detectado conectado sem downloads extras.",
    embed_inst_confirm_space_switch: "Trocar o embedder ativo de {{from}} para {{to}} invalidará os vetores do espaço anterior e iniciará um re-embedding 1024d automático em segundo plano. Continuar?",
    embed_inst_docker_host_hint: "Dica Docker/Podman: para autodetectar um embedder já rodando no host, faça-o escutar em 0.0.0.0 (não apenas 127.0.0.1) ou use --network host.",
    local_llms_detected: "LLMs locais detectados neste equipamento",
    local_llms_btn_use: "Usar",
    local_llms_rescan: "Reescanear",
    local_llms_models_count: "+{{n}} mais",
    local_llms_applied_toast: "Upstream atualizado para {{url}}.",
    embed_inst_btn_cancel: "Cancelar",
    embed_inst_btn_show: "Mostrar instalador de Embedder 1024d",
    embed_inst_dismiss: "Ocultar",
    embed_inst_recommended: "Recomendado",
    embed_inst_ollama_missing: "Ollama :11434 não detectado",
    embed_inst_disk_badge: "Disco livre: {{gb}} GB",
    embed_inst_low_disk: "Espaço em disco insuficiente ({{mb}} MB disponíveis; mínimo de {{min}} MB necessário).",
    embed_inst_low_ram: "Menos de 8 GB de RAM detectados ({{gb}} GB) — recomenda-se Harrier Q4 (~373 MB).",
    embed_inst_state_idle: "PRONTO",
    embed_inst_state_downloading: "BAIXANDO",
    embed_inst_state_extracting: "EXTRAINDO",
    embed_inst_state_starting: "INICIANDO",
    embed_inst_state_ready: "ATIVO",
    embed_inst_state_error: "ERRO",
    embed_inst_state_canceled: "CANCELADO",
    embed_inst_ready_toast: "Embedder local 1024d ativo; backfill em segundo plano iniciado.",
    embed_inst_canceled_toast: "Download cancelado e arquivos parciais .part removidos.",
    embed_inst_disabled_toast: "Embedder vetorial desativado (busca léxica + AST de 3 pernas permanece ativa).",
    embed_inst_open_settings: "Abrir Configurações",
  },
  zh: {
    tagline: "上下文网关 · 四路混合 RAG · 多智能体黑板",
    project_label: "知识库",
    btn_settings: "设置",
    btn_connect: "连接客户端",
    btn_selfcheck: "实时自检",
    btn_report: "导出报告",
    auto_label: "自动",
    tab_sessions: "会话",
    nav_toggle: "折叠 / 展开侧边栏",
    kb_picker_tip: "当前知识库（项目命名空间）",
    lang_tip: "界面语言",
    btn_selfcheck_tip: "对 PostgreSQL HNSW、CPU 嵌入器、上游 LLM 与四路 RRF 检索进行非破坏性实时自检",
    btn_report_tip: "下载包含数据库统计、生效开关、会话节省与真值账本的 Markdown 报告",
    btn_settings_tip: "上游/嵌入器地址、语言、日期格式与 ReFold 参数",
    btn_connect_tip: "代理地址与可复制 JSON（MCP、OpenCode、Open WebUI）及 SKILL.md 下载",
    policies_label: "策略",
    theme_to_light: "浅色",
    theme_to_dark: "深色",
    kv_safe: "KV 安全 (<{{pct}}%)",
    kv_safe_tip: "无折叠且峰值上下文低于 {{pct}}% 水位线：前缀 (KV 缓存) 完整保留，因此没有可显示的节省。",
    about_title: "关于 sfoltire",
    about_version: "版本",
    about_stack: "运行时技术栈",
    client_drop_tip: "客户端侧的提示词缩减（本轮 sfoltire 未执行折叠）",
    compaction_tip: "sfoltire 压缩（折叠生效期间下降 ≥10%）",
    col_updated_tip: "会话最后活跃时间（点击排序）",
    col_model_tip: "客户端发送的 LLM 模型标识（点击排序）",
    col_msgs_tip: "该会话记录的消息总数（点击排序）",
    col_ctx_tip: "当前提示词 Token 数与后端上限占比及 sfoltire 实际压缩次数（点击排序）",
    col_cache_tip: "各轮次 KV 前缀缓存平均命中率 — 越高表示预填充越快（点击排序）",
    col_folded_tip: "ReFold 折叠存入 PostgreSQL 情景记忆的唯一大块数量（点击排序）",
    col_saved_tip: "通过折叠/压缩估算节省的提示词 Token（点击排序）",
    col_toks_tip: "平均生成速度（输出 Token/秒，点击排序）",
    col_ttft_tip: "首 Token 延迟 — 从请求开始到首个生成 Token 到达的时间（点击排序）",
    job_open_session_tip: "点击跳转到实时会话",
    job_open_kb_tip: "点击查看该知识块的最近记录",
    tab_search: "四路混合检索",
    tab_truth: "真值黑板与注入",
    tab_kbs: "知识库管理",
    tab_compare: "并排对比",
    tab_graph: "知识图谱",
    tab_system: "系统监控",
    sessions_title: "会话列表",
    btn_clear_sessions: "清理",
    btn_clear_view: "清空",
    btn_refresh: "刷新",
    messages_title: "消息记录",
    role_all: "全部",
    only_pruned: "仅显示折叠项",
    recent_blocks_title: "最近内存块",
    btn_reindex: "重新索引项目",
    search_query_label: "检索词（代码、符号或自然语言）",
    global_search_label: "全局跨库检索 (*)",
    exclude_folds_label: "隐藏会话临时思考块 (think/tool)",
    btn_search: "检索",
    truth_title: "多智能体黑板与尾部实时注入 (Pins)",
    btn_filter: "筛选",
    report_fact_title: "登记事实 / 注入实时提示词钉子",
    btn_preset_pin: "+ 实时尾部注入 (Pin)",
    pin_hint:
      "提示：使用谓词 \"pin\" 或 \"live_*\" 搭配 VERIFIED_TRUE，可在每次请求尾部注入实时修正数据（0% 前缀 KV 缓存失效）。",
    btn_save_fact: "保存事实 / Pin",
    kbs_title: "知识库管理 (四路混合 RAG)",
    btn_reset_db: "清空数据库",
    kb_new_title: "+ 新建 / 导入知识库",
    kb_index_now: "立即索引文件夹路径",
    kb_activate_now: "设为代理与 MCP 默认库",
    btn_create_kb: "创建 / 导入知识库",
    compare_title: "知识库与会话折叠块并排对比",
    btn_compare: "开始对比",
    graph_title: "第四路 PPR 知识图谱浏览器",
    btn_build_doc_graph: "构建文档/会话图谱",
    btn_rebuild_ast: "重建 AST 与图谱",
    graph_hubs_title: "高连接度核心节点 (Hubs)",
    graph_edges_title: "图谱边抽样 (源 → 目标)",
    system_title: "实时活动、CPU 向量服务与子系统监控",
    btn_reembed_all: "升级 / 补全全部向量 (1024d)",
    embed_queues_title: "各知识库向量队列与 1024d 覆盖率",
    jobs_title: "运行中的推理流与后台任务",
    idle: "空闲",
    working: "运行中",
    select_session: "请选择一个会话。",
    no_sessions: "当前知识库暂无会话。",
    no_blocks: "当前知识库暂无内存块。",
    no_facts: "暂无符合筛选条件的事实。",
    settings_modal_title: "系统设置 (局域网 / Windows / 界面 / ReFold)",
    kpi_verified: "已验证真值",
    kpi_verified_sub: "当前有效事实 (含 {{pins}} 个尾部注入)",
    kpi_claimed: "待验证假设 (CLAIMED)",
    kpi_claimed_sub: "{{contested}} 争议 · {{consensus}} T1 共识",
    kpi_stale: "过期 / 已替代",
    kpi_stale_sub: "文件修改或更新时自动失效",
    kpi_falsified: "已证伪 (FALSIFIED)",
    kpi_falsified_sub: "已被推翻的记录",
    kpi_agents: "智能体 / 模型数",
    kpi_agents_sub: "{{cross}} 次跨智能体协同验证",
    st_VERIFIED_TRUE: "已验证",
    st_CLAIMED: "待验证",
    st_STALE: "已过期",
    st_SUPERSEDED: "已替代",
    st_FALSIFIED: "已证伪",
    ctx_open: "查看详情",
    ctx_copy: "复制",
    ctx_cut: "剪切",
    ctx_paste: "粘贴",
    ctx_select_all: "全选",
    ctx_clear_field: "清空输入框",
    ctx_delete: "删除",
    watermark: "水位线",
    btn_test: "测试",
    btn_testing: "测试中…",
    probe_ok: "OK — {{model}}",
    probe_unreachable: "无法访问 — 请检查 URL、服务以及防火墙设置",
    probe_failed: "探测失败 — {{error}}",
    probe_model_missing: "（未报告模型）",
    probe_ctx: "ctx: {{ctx}}",
    probe_ctx_mismatch: "警告：Max Context Override（{{override}}）超过检测到的上下文（{{detected}}）——运行时会丢弃超出实际窗口的内容。",
    settings_db_note: "在此保存的设置存储在 PostgreSQL 中，并会覆盖 .env。",
    settings_hysteresis_error: "滞后倒置：当两者都大于 0 时，target_low_pct 必须小于 activate_pct。",
    connect_modal_title: "连接客户端与 MCP",
    connect_flow_hint: "客户端 → sfoltire {{endpoint}} → Ollama / LM Studio / llama.cpp",
    connect_tab_mcp: "MCP 客户端 (mcpServers)",
    connect_tab_opencode: "OpenCode",
    connect_tab_openwebui: "Open WebUI",
    connect_note_mcp_native: "合并到客户端的 MCP JSON — Cline、Roo Code、Claude Code、LM Studio、MinAgent、Cherry Studio。`cwd` 固定工作目录，使 `sfoltire mcp` 能找到同一个 .env。",
    connect_note_mcp_docker: "合并到客户端的 MCP JSON — Cline、Roo Code、Claude Code、LM Studio、MinAgent、Cherry Studio。命令通过 `docker exec` 调用运行中的容器。",
    connect_note_opencode: "添加一个独立的 sfoltire 提供商，保持原生 ollama 提供商不变 — 更改其 baseURL 会导致 /api/tags 发现出现 UnsupportedPackageError。现有会话在运行 /models 并选择 sfoltire/<model> 之前仍使用旧提供商。",
    connect_note_openwebui: "管理设置 → 连接 → OpenAI API → 添加此 URL 和密钥，然后选择模型。",
    connect_proxy_url: "代理地址",
    connect_copy_url: "复制 URL",
    connect_copy_json: "复制 JSON",
    connect_copied: "{{label}} 已复制到剪贴板。",
    connect_copy_failed: "复制失败 — {{error}}",
    connect_docker_note: "sfoltire 正在 Docker 容器 `{{container}}` 内运行 — 命令使用 `docker exec -i {{container}} sfoltire mcp`。若容器名与 HOSTNAME 不同可设置 `SFOLTIRE_CONTAINER_NAME`。",
    connect_runtime_failed: "无法从网关获取运行时信息 — {{error}}；已回退为从 URL 派生的值。",
    connect_skill_download: "下载 SKILL.md",
    connect_endpoint_line: "当前端点 {{endpoint}}/v1 · 二进制文件 {{exe}} · 工作目录 {{cwd}}",
    connect_endpoint_line_docker: "当前端点 {{endpoint}}/v1 · Docker 容器 `{{container}}`（`docker exec`）",
    range_all: "全部",
    splitter_tip: "拖动调整宽度 · 双击重置",
    btn_reset_layout: "重置布局",
    layout_reset_ok: "布局已恢复默认设置。",
    msg_no_visible_text: "（无可见文本 — 仅推理或工具调用）",
    st_CONTESTED: "有争议",
    st_CONSENSUS_SUPPORTED: "共识支持",
    tier_tip_T0: "T0 — 未验证声明",
    tier_tip_T1: "T1 — 观察或引用证据",
    tier_tip_T2: "T2 — 可验证的执行/测试证据",
    tier_tip_T3: "T3 — 确定性/权威证据",
    search_regex_label: "正则（可选）",
    search_expand_label: "扩展词（逗号分隔）",
    search_empty_err: "请输入查询词或正则表达式。",
    connect_tab_http_mcp: "HTTP MCP / Claude & Codex",
    connect_note_http_mcp: "使用原生 Streamable HTTP MCP 端点，或直接使用 Anthropic（/v1/messages）和 OpenAI Responses（/v1/responses）协议转换器。",
    connect_tab_cloud: "云端多上游 (/u/<alias>/v1)",
    connect_note_cloud: "通过 sfoltire 路由云端提供商（OpenCode、OpenRouter、Anthropic、OpenAI），即可启用 ReFold、EpochPolicy 缓存节省、尾部实时注入以及会话完整记录（仅用 MCP 只能暴露工具）。客户端 Authorization 头仅在内存中透传，绝不写入 PostgreSQL。",
    truth_include_revoked: "包含已撤销",
    truth_include_revoked_tip: "显示带审计元数据的逻辑撤销与已替代记录",
    truth_detail_title: "认识论档案",
    truth_detail_close: "关闭",
    truth_detail_loading: "正在加载档案…",
    truth_detail_postulated: "主张内容（命题与作用域）",
    truth_detail_witnesses: "验证依据（确定性见证）",
    truth_detail_graph: "辩论图谱与跨模型家族裁决",
    truth_detail_no_witnesses: "尚未附加确定性见证。可使用 mem:<id>[#Lx-Ly|#json:/ptr=val]、code:<id>[#Lx-Ly]、file:<path>、event:<event_id> 或 count_exact:<mode>[@<scope>]:<pattern>:<N> 晋升至 T3。",
    truth_detail_no_edges: "暂无辩论边或双通盲审裁决记录。",
    truth_detail_downgrade_label: "降级为 CLAIMED 的原因",
    truth_detail_revoked_label: "已审计逻辑撤销",
    truth_detail_entailment: "蕴含声明",
    truth_detail_open_mem: "打开内存块",
    truth_detail_empty_value: "完整 JSON 值",
    truth_detail_cluster: "聚类",
    truth_detail_confidence: "置信度",
    truth_detail_falsifier: "证伪条件",
    truth_detail_crux: "关键验证命令",
    truth_detail_deps: "依赖路径",
    truth_detail_scope: "ATMS 作用域",
    truth_detail_edges: "图谱边",
    truth_detail_adjudications: "双通盲审裁决",
    truth_detail_verified_rust: "Rust 已验证",
    truth_detail_swap_ok: "换位一致",
    truth_detail_swap_fail: "已拒绝 / 偏差",
    truth_detail_pending: "待决",
    truth_detail_inspect_peer: "查看",
    truth_detail_revoked_badge: "已撤销",
    confirm_revoke_verified: "确认撤销生效中的 VERIFIED_TRUE（Tier >= 2）事实 #{{id}}？\n\n将通过已审计逻辑撤销标记为 SUPERSEDED（force=true）。",
    truth_revoked_ok: "事实 #{{id}} 已逻辑撤销。",
    ctx_inspect: "查看档案",
    upstreams_section_title: "附加上游别名 (/u/<alias>/v1)",
    upstreams_section_note: "API 密钥以原子方式写入 .env（0600 权限，自动备份 .env.bak）并在内存中即时热加载——绝不存入 PostgreSQL。",
    upstreams_empty: "尚未配置附加上游别名。",
    upstreams_btn_add: "+ 添加上游",
    upstreams_btn_save_alias: "保存别名",
    upstreams_btn_copy_env: "复制 .env 配置块",
    upstreams_key_set: "已配置 API 密钥",
    upstreams_key_none: "无密钥（客户端透传）",
    upstreams_saved_ok: "上游 /u/{{alias}}/v1 已热加载并写入 .env。",
    upstreams_saved_mem_only: "上游 /u/{{alias}}/v1 已在内存中热加载（.env 不可写——请复制 .env 配置块以便重启后保留）。",
    upstreams_deleted_ok: "上游 '{{alias}}' 已删除。",
    upstreams_confirm_delete: "确认删除上游 '{{alias}}' (/u/{{alias}}/v1)？",
    upstreams_alias_label: "别名 ([a-z0-9_-]+，如 openrouter)",
    upstreams_url_label: "OpenAI 兼容基础 URL",
    upstreams_key_label: "API 密钥（仅写入 .env / 内存，可选）",
    upstreams_ctx_label: "最大上下文上限 (0 = /models 目录检测)",
    upstreams_model_label: "默认模型（可选）",
    upstreams_thinking_label: "思考开关模式",
    truth_btn_copy_refute: "复制反驳审计提示词",
    truth_btn_copy_refute_tip: "复制只读审计提示词，供另一 AI/模型检查仓库并通过 MCP 提交 truth_adjudicate",
    truth_refute_prompt_intro: "只读认识论审计（请勿修改仓库文件）。请独立核实或反驳 sfoltire 真值账本中的以下声明：",
    truth_refute_prompt_steps: "请直接检查仓库源码（使用 `code_inspect`、`search_hybrid`、`count_exact` 或只读文件读取），并通过 sfoltire MCP 提交结论：\n1. 若有确定性证据支持：`truth_adjudicate(op=\"witness\", fact_id={{id}}, project=\"{{project}}\", witness_ref=\"file:<path>#Lx-Ly\" | \"code:<mem_id>\" | \"count_exact:<mode>:<pattern>:<N>\")`\n2. 若与源码矛盾或作用域过宽：`truth_adjudicate(op=\"challenge\", fact_id={{id}}, project=\"{{project}}\", proposition=\"<精确反驳命题>\", citations=[\"file:<path>#Lx-Ly\"], crux_cmd=\"<可验证命令>\")`\n3. 若已处于争议状态：先调用 `truth_adjudicate(op=\"dossier\", fact_id={{id}}, project=\"{{project}}\")`，再提交 `truth_adjudicate(op=\"verdict\", ...)`。",
    sessions_truncated_note: "当前显示最近 {{count}} 个会话（上限：{{limit}}）。",
    sessions_btn_load_more: "加载更多",
    version_banner_text: "sfoltire 已更新至 v{{version}}（100% 离线本地运行）。",
    version_banner_changelog: "查看更新日志",
    version_banner_releases: "版本发布",
    version_banner_dismiss: "关闭",
    stream_phase_prefill: "预填充",
    stream_phase_thinking: "思考中",
    stream_phase_content: "输出中",
    stream_phase_tool_call: "工具调用",
    embed_inst_title: "本地 1024d 向量模型安装器",
    embed_inst_sub: "在 sfoltire 保持在线的同时，一键下载并启动白名单本地 1024d 嵌入服务（实时进度条）。",
    embed_inst_docker_title: "Docker 向量嵌入服务",
    embed_inst_docker_note: "Docker 容器内已禁用原生二进制下载。sfoltire 会立即以三路检索模式启动，并在 {{url}} 就绪后自动激活 1024d 向量检索与后台补全。",
    embed_inst_docker_ready: "已就绪 ({{model}})",
    embed_inst_docker_starting: "正在启动 / 加载权重…",
    embed_inst_docker_disabled: "向量已禁用",
    embed_inst_btn_ext_url: "配置外部 URL",
    embed_inst_btn_disable: "禁用向量检索",
    embed_inst_btn_install: "安装嵌入服务",
    embed_inst_btn_switch: "切换 / 安装嵌入服务",
    embed_inst_btn_change: "切换 / 安装其他",
    embed_inst_btn_collapse: "收起",
    embed_inst_active_row: "当前活跃向量服务：{{model}} (1024d)",
    embed_inst_in_use: "✓ 运行中",
    embed_inst_btn_already_active: "✓ 当前已在本机启用",
    embed_inst_detected_row: "检测到本机运行中服务：{{model}} ({{url}})",
    embed_inst_btn_adopt: "立即接入 (0 MB)",
    embed_inst_adopted_toast: "已自动接入本机向量服务，无需重复下载。",
    embed_inst_confirm_space_switch: "将当前向量服务从 {{from}} 切换为 {{to}} 会使旧向量空间失效，并在后台自动重新生成 1024d 向量。是否继续？",
    embed_inst_docker_host_hint: "Docker/Podman 提示：若要自动发现宿主机上已运行的向量服务，请让其监听 0.0.0.0（而非仅 127.0.0.1），或使用 --network host。",
    local_llms_detected: "检测到本机运行中的 LLM 服务",
    local_llms_btn_use: "使用",
    local_llms_rescan: "重新扫描",
    local_llms_models_count: "等 {{n}} 个模型",
    local_llms_applied_toast: "已切换上游地址至 {{url}}。",
    embed_inst_btn_cancel: "取消",
    embed_inst_btn_show: "显示 1024d 向量安装器",
    embed_inst_dismiss: "隐藏",
    embed_inst_recommended: "推荐",
    embed_inst_ollama_missing: "未检测到 Ollama :11434",
    embed_inst_disk_badge: "可用磁盘：{{gb}} GB",
    embed_inst_low_disk: "可用磁盘空间不足（当前 {{mb}} MB，至少需要 {{min}} MB）。",
    embed_inst_low_ram: "检测到内存低于 8 GB（{{gb}} GB）—— 推荐使用 Harrier Q4（~373 MB）。",
    embed_inst_state_idle: "待命",
    embed_inst_state_downloading: "下载中",
    embed_inst_state_extracting: "解压中",
    embed_inst_state_starting: "启动中",
    embed_inst_state_ready: "已就绪",
    embed_inst_state_error: "错误",
    embed_inst_state_canceled: "已取消",
    embed_inst_ready_toast: "本地 1024d 向量服务已激活，已触发后台块补全。",
    embed_inst_canceled_toast: "已取消下载并清理残留 .part 文件。",
    embed_inst_disabled_toast: "已禁用向量嵌入（三路词法 + AST 图谱检索继续运行）。",
    embed_inst_open_settings: "打开设置",
  },
};

const state = {
  project: localStorage.getItem("sfoltire.project") || "",
  token: localStorage.getItem("sfoltire.token") || "",
  theme: localStorage.getItem("sfoltire.theme") || "dark",
  lang: localStorage.getItem("sfoltire.lang") || "es",
  dateFormat: localStorage.getItem("sfoltire.dateFormat") || "24h",
  sessionsRange: localStorage.getItem("sfoltire.sessionsRange") || "all",
  sessionsLimit: 0,
  sessionsTruncated: false,
  langSyncedOnce: Boolean(localStorage.getItem("sfoltire.lang")),
  auto: localStorage.getItem("sfoltire.auto") !== "0",
  health: null,
  activity: null,
  blackboard: null,
  projects: [],
  sessions: [],
  messages: [],
  blocks: [],
  facts: [],
  selectedFactId: null,
  factDetail: null,
  selectedSession: "",
  msgRoleFilter: "",
  msgOnlyPruned: false,
  msgQuery: "",
  lastSearch: null,
  lastSearchAt: 0,
  searchActive: false,
  lastUpdate: 0,
  background: false,
  sigs: {},
  projectsAt: 0,
  projectSig: "",
  cmpSessionsA: [],
  cmpSessionsB: [],
  failures: 0,
  embedderStatus: null,
  localServices: null,
  localServicesAt: 0,
  localServicesLoading: false,
  selectedEmbedPreset: localStorage.getItem("sfoltire.embedPreset") || "harrier-q4",
  systemEmbedBannerDismissed: sessionStorage.getItem("sfoltire.hideSysEmbedBanner") === "1",
};

function t(key) {
  const dict = I18N[state.lang] || I18N.es;
  return dict[key] || I18N.en[key] || key;
}

function applyI18n() {
  document.documentElement.lang = state.lang || "es";
  const langSelect = $("#lang-select");
  if (langSelect && langSelect.value !== state.lang) {
    langSelect.value = state.lang;
  }
  $$("[data-i18n]").forEach((el) => {
    const key = el.getAttribute("data-i18n");
    if (key) el.textContent = t(key);
  });
  $$("[data-i18n-title]").forEach((el) => {
    const key = el.getAttribute("data-i18n-title");
    if (key) el.title = t(key);
  });
  const themeLbl = $("#theme-label");
  if (themeLbl) {
    themeLbl.textContent = t(state.theme === "dark" ? "theme_to_light" : "theme_to_dark");
  }
  state.sigs = {};
  if (state.health) {
    renderPills();
    renderActivityPill();
    renderFlags();
  }
}

const REFRESH_MS = {
  base: 15000,
  busy: 2500,
  max: 120000,
  searchStale: 90000,
  projects: 30000,
};

let refreshTimer = null;
let refreshing = false;

function unchanged(key, data) {
  let signature;
  try {
    signature = JSON.stringify(data);
  } catch {
    return false;
  }
  if (state.sigs[key] === signature) return true;
  state.sigs[key] = signature;
  return false;
}

// ── progress + live indicator ──────────────────────────────────────────────

let inflight = 0;

function progressStart() {
  inflight += 1;
  if (!state.background) $("#progress").classList.add("active");
}

function progressEnd() {
  inflight = Math.max(0, inflight - 1);
  if (inflight === 0) $("#progress").classList.remove("active");
}

function touchLive() {
  state.lastUpdate = Date.now();
  const node = $("#live-status");
  if (!node) return;
  node.classList.remove("updating");
  node.lastChild.textContent = new Date(state.lastUpdate).toLocaleTimeString();
  node.title = "Last refresh: " + fmtTime(new Date(state.lastUpdate).toISOString());
}

function markUpdating() {
  const node = $("#live-status");
  if (node && !state.background) node.classList.add("updating");
}

async function background(fn) {
  const previous = state.background;
  state.background = true;
  try {
    return await fn();
  } finally {
    state.background = previous;
  }
}

// ── DOM helpers ────────────────────────────────────────────────────────────

function h(tag, props, ...children) {
  const el = document.createElement(tag);
  for (const [key, value] of Object.entries(props || {})) {
    if (value === null || value === undefined || value === false) continue;
    if (key === "class") el.className = value;
    else if (key === "text") el.textContent = String(value);
    else if (key === "value") el.value = value;
    else if (key === "checked") el.checked = Boolean(value);
    else if (key.startsWith("on") && typeof value === "function") {
      el.addEventListener(key.slice(2), value);
    } else if (value === true) el.setAttribute(key, "");
    else el.setAttribute(key, String(value));
  }
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    el.append(child instanceof Node ? child : document.createTextNode(String(child)));
  }
  return el;
}

function cell(text, cls) {
  return h("td", { class: cls || "" }, text === null || text === undefined ? "—" : String(text));
}

function parseSortValue(raw) {
  const s = String(raw || "").trim();
  if (!s || s === "—") return { kind: "empty", num: -Infinity, str: "" };
  const dateMatch = s.match(/^(\d{2})\/(\d{2})\/(\d{4}) (\d{2}):(\d{2}):(\d{2})$/);
  if (dateMatch) {
    const dt = new Date(`${dateMatch[3]}-${dateMatch[2]}-${dateMatch[1]}T${dateMatch[4]}:${dateMatch[5]}:${dateMatch[6]}`).getTime();
    if (!Number.isNaN(dt)) return { kind: "num", num: dt, str: s };
  }
  const isoMatch = s.match(/^(\d{4}-\d{2}-\d{2})[ T](\d{2}:\d{2}:\d{2})$/);
  if (isoMatch) {
    const dt = new Date(`${isoMatch[1]}T${isoMatch[2]}`).getTime();
    if (!Number.isNaN(dt)) return { kind: "num", num: dt, str: s };
  }
  const tokMatch = s.match(/^~?(\d+(?:[.,]\d+)?)\s*([KM])(?:\s|\(|$)/i);
  if (tokMatch) {
    let v = Number(tokMatch[1].replace(",", "."));
    if (tokMatch[2].toUpperCase() === "K") v *= 1000;
    if (tokMatch[2].toUpperCase() === "M") v *= 1000000;
    if (Number.isFinite(v)) return { kind: "num", num: v, str: s };
  }
  const cleanNum = s.replace(/\s*(ms|%|d|tok\/s|tok)$/i, "").replace(/\./g, "").replace(",", ".");
  if (/^-?\d+(?:\.\d+)?$/.test(cleanNum)) {
    const v = Number(cleanNum);
    if (Number.isFinite(v)) return { kind: "num", num: v, str: s };
  }
  return { kind: "str", num: 0, str: s.toLowerCase() };
}

const RESIZABLE_PANEL_IDS = [
  "sessions-table",
  "messages",
  "blocks-table",
  "jobs-container",
  "embed-queues-table",
  "truth-table",
  "kbs-table",
  "graph-hubs-table",
  "graph-edges-table",
];

function readJsonStorage(key) {
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return {};
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === "object" ? parsed : {};
  } catch {
    return {};
  }
}

function writeJsonStorage(key, obj) {
  try {
    localStorage.setItem(key, JSON.stringify(obj));
  } catch {
    // ignore quota errors
  }
}

function restorePanelHeights() {
  const saved = readJsonStorage("sfoltire.panelHeights");
  const maxMsgPx = Math.max(960, Math.round((window.innerHeight || 900) * 1.15));
  let changed = false;
  for (const id of RESIZABLE_PANEL_IDS) {
    const el = document.getElementById(id);
    if (!el) continue;
    const px = Number(saved[id]);
    if (id === "messages" && Number.isFinite(px) && px > maxMsgPx) {
      delete saved[id];
      changed = true;
      continue;
    }
    if (Number.isFinite(px) && px >= 80) {
      el.style.height = `${Math.round(px)}px`;
      if (id === "messages") el.style.flex = "0 0 auto";
    }
  }
  if (changed) writeJsonStorage("sfoltire.panelHeights", saved);
}

function wirePanelHeightPersistence() {
  restorePanelHeights();
  let activeEl = null;
  let activeId = "";
  let startHeight = 0;
  let startStyleHeight = "";

  const commitHeight = (el, id) => {
    if (!el || !id) return;
    if (el.offsetParent === null) return;
    if (el.style.height === startStyleHeight) return;
    if (id === "messages") el.style.flex = "0 0 auto";
    const hPx = Math.round(el.offsetHeight);
    if (hPx < 80) return;
    if (Math.abs(hPx - startHeight) < 2) return;
    el.style.height = `${hPx}px`;
    const saved = readJsonStorage("sfoltire.panelHeights");
    saved[id] = hPx;
    writeJsonStorage("sfoltire.panelHeights", saved);
    startHeight = hPx;
    startStyleHeight = el.style.height;
  };

  let ro = null;
  if (typeof ResizeObserver === "function") {
    ro = new ResizeObserver((entries) => {
      for (const entry of entries) {
        const el = entry.target;
        if (el !== activeEl) continue;
        if (el.offsetParent === null || el.offsetHeight < 80) continue;
        if (activeId === "messages" && el.style.height !== startStyleHeight) {
          el.style.flex = "0 0 auto";
        }
      }
    });
  }

  for (const id of RESIZABLE_PANEL_IDS) {
    const el = document.getElementById(id);
    if (!el) continue;
    if (ro) ro.observe(el);
    el.addEventListener("pointerdown", () => {
      if (el.offsetParent === null || el.offsetHeight < 80) return;
      activeEl = el;
      activeId = id;
      startHeight = Math.round(el.offsetHeight);
      startStyleHeight = el.style.height;
    });
  }

  const finish = () => {
    if (activeEl) {
      commitHeight(activeEl, activeId);
      activeEl = null;
      activeId = "";
      startStyleHeight = "";
    }
  };
  window.addEventListener("pointerup", finish);
  window.addEventListener("pointercancel", finish);
}

function applySessionsSplitPct(pctVal) {
  const split = $(".sessions-split");
  if (!split) return;
  const clamped = Math.min(72, Math.max(28, Number(pctVal) || 46));
  split.style.setProperty("--sessions-split-left", `${clamped.toFixed(2)}fr`);
  split.style.setProperty("--sessions-split-right", `${(100 - clamped).toFixed(2)}fr`);
}

function wireSessionsSplitter() {
  const split = $(".sessions-split");
  const splitter = $("#sessions-splitter");
  if (!split || !splitter) return;
  const stored = Number(localStorage.getItem("sfoltire.sessionsSplitPct"));
  if (Number.isFinite(stored) && stored >= 28 && stored <= 72) {
    applySessionsSplitPct(stored);
  }
  let dragging = false;
  let moved = false;
  let lastPct = Number.isFinite(stored) && stored >= 28 && stored <= 72 ? stored : 46;

  splitter.addEventListener("pointerdown", (ev) => {
    if (ev.button !== 0) return;
    ev.preventDefault();
    dragging = true;
    moved = false;
    splitter.classList.add("dragging");
    splitter.setPointerCapture(ev.pointerId);
  });
  splitter.addEventListener("pointermove", (ev) => {
    if (!dragging) return;
    const rect = split.getBoundingClientRect();
    if (rect.width <= 0) return;
    const pctVal = Math.min(72, Math.max(28, ((ev.clientX - rect.left) / rect.width) * 100));
    moved = true;
    lastPct = pctVal;
    applySessionsSplitPct(pctVal);
  });
  const endDrag = (ev) => {
    if (!dragging) return;
    dragging = false;
    splitter.classList.remove("dragging");
    if (ev && ev.pointerId != null && splitter.hasPointerCapture(ev.pointerId)) {
      splitter.releasePointerCapture(ev.pointerId);
    }
    if (moved) {
      localStorage.setItem("sfoltire.sessionsSplitPct", lastPct.toFixed(2));
    }
  };
  splitter.addEventListener("pointerup", endDrag);
  splitter.addEventListener("pointercancel", endDrag);
  splitter.addEventListener("dblclick", (ev) => {
    ev.preventDefault();
    lastPct = 46;
    localStorage.removeItem("sfoltire.sessionsSplitPct");
    split.style.removeProperty("--sessions-split-left");
    split.style.removeProperty("--sessions-split-right");
  });
}

function resetUserLayout() {
  localStorage.removeItem("sfoltire.panelHeights");
  localStorage.removeItem("sfoltire.colWidths");
  localStorage.removeItem("sfoltire.sessionsSplitPct");
  for (const id of RESIZABLE_PANEL_IDS) {
    const el = document.getElementById(id);
    if (!el) continue;
    el.style.height = "";
    if (id === "messages") el.style.flex = "";
  }
  const split = $(".sessions-split");
  if (split) {
    split.style.removeProperty("--sessions-split-left");
    split.style.removeProperty("--sessions-split-right");
  }
  state.sigs = {};
  renderSessions();
  renderBlocks();
  renderTruth();
  renderKnowledgeBases();
  renderSystem();
  if ($("#tab-graph")?.classList.contains("active")) refreshGraph().catch(() => {});
  toast(t("layout_reset_ok"));
}

function table(headers, rows, emptyText, headerTitles, tableId) {
  const tbody = h("tbody");
  if (!rows.length) {
    tbody.append(
      h("tr", {}, h("td", { class: "empty", colspan: String(headers.length) }, emptyText || "No rows."))
    );
  } else {
    for (const row of rows) tbody.append(row);
  }

  const allColWidths = tableId ? readJsonStorage("sfoltire.colWidths") : {};
  const savedCols = tableId && allColWidths[tableId] && typeof allColWidths[tableId] === "object"
    ? allColWidths[tableId]
    : null;
  let hasSavedCols = false;
  const cols = headers.map((_, colIdx) => {
    const col = h("col");
    const w = savedCols ? Number(savedCols[colIdx]) : NaN;
    if (Number.isFinite(w) && w >= 48) {
      col.style.width = `${Math.round(w)}px`;
      hasSavedCols = true;
    }
    return col;
  });
  const colgroup = h("colgroup", {}, ...cols);

  let sortCol = -1;
  let sortDir = 1;
  let suppressSortUntil = 0;
  let tbl = null;
  const ths = headers.map((label, colIdx) => {
    const isAction = !label;
    const isNum = Boolean(rows[0]?.children[colIdx]?.classList?.contains("num"));
    const thCls = [isAction ? "" : "sortable", isNum ? "num" : ""].filter(Boolean).join(" ");
    const tip = (headerTitles && headerTitles[colIdx]) || (isAction ? "" : "Click to sort");
    const resizer = h("span", { class: "col-resizer", title: t("splitter_tip") });
    const th = h("th", { class: thCls, title: tip }, label, resizer);

    resizer.addEventListener("pointerdown", (ev) => {
      if (ev.button !== 0 || !tbl) return;
      ev.stopPropagation();
      ev.preventDefault();
      resizer.setPointerCapture(ev.pointerId);
      resizer.classList.add("resizing");
      if (!tbl.classList.contains("has-fixed-cols")) {
        ths.forEach((otherTh, idx) => {
          const w = Math.max(48, Math.round(otherTh.getBoundingClientRect().width));
          cols[idx].style.width = `${w}px`;
        });
        tbl.classList.add("has-fixed-cols");
      }
      const startX = ev.clientX;
      const startW = Math.max(48, Math.round(th.getBoundingClientRect().width));
      const onMove = (moveEv) => {
        const nextW = Math.max(48, Math.round(startW + (moveEv.clientX - startX)));
        cols[colIdx].style.width = `${nextW}px`;
      };
      const onUp = (upEv) => {
        resizer.classList.remove("resizing");
        if (upEv && upEv.pointerId != null && resizer.hasPointerCapture(upEv.pointerId)) {
          resizer.releasePointerCapture(upEv.pointerId);
        }
        resizer.removeEventListener("pointermove", onMove);
        resizer.removeEventListener("pointerup", onUp);
        resizer.removeEventListener("pointercancel", onUp);
        suppressSortUntil = Date.now() + 250;
        if (tableId) {
          const map = readJsonStorage("sfoltire.colWidths");
          const entry = {};
          cols.forEach((c, idx) => {
            const parsed = parseInt(c.style.width, 10);
            if (Number.isFinite(parsed) && parsed >= 48) entry[idx] = parsed;
          });
          map[tableId] = entry;
          writeJsonStorage("sfoltire.colWidths", map);
        }
      };
      resizer.addEventListener("pointermove", onMove);
      resizer.addEventListener("pointerup", onUp);
      resizer.addEventListener("pointercancel", onUp);
    });

    resizer.addEventListener("click", (ev) => {
      ev.stopPropagation();
    });

    resizer.addEventListener("dblclick", (ev) => {
      ev.stopPropagation();
      ev.preventDefault();
      suppressSortUntil = Date.now() + 250;
      cols.forEach((c) => {
        c.style.width = "";
      });
      if (tbl) tbl.classList.remove("has-fixed-cols");
      if (tableId) {
        const map = readJsonStorage("sfoltire.colWidths");
        delete map[tableId];
        writeJsonStorage("sfoltire.colWidths", map);
      }
    });

    if (!isAction && rows.length > 1) {
      th.addEventListener("click", () => {
        if (Date.now() < suppressSortUntil) return;
        if (sortCol === colIdx) sortDir = -sortDir;
        else {
          sortCol = colIdx;
          sortDir = 1;
        }
        ths.forEach((other, i) => {
          other.classList.remove("sort-asc", "sort-desc");
          if (i === colIdx) other.classList.add(sortDir === 1 ? "sort-asc" : "sort-desc");
        });
        const sorted = Array.from(tbody.querySelectorAll("tr")).sort((ra, rb) => {
          const ca = parseSortValue(ra.children[colIdx]?.textContent);
          const cb = parseSortValue(rb.children[colIdx]?.textContent);
          if (ca.kind === "empty" && cb.kind !== "empty") return 1;
          if (cb.kind === "empty" && ca.kind !== "empty") return -1;
          if (ca.kind === "num" && cb.kind === "num") {
            return (ca.num - cb.num) * sortDir;
          }
          return ca.str.localeCompare(cb.str) * sortDir;
        });
        tbody.replaceChildren(...sorted);
      });
    }
    return th;
  });

  const thead = h("thead", {}, h("tr", {}, ...ths));
  tbl = h("table", { class: hasSavedCols ? "has-fixed-cols" : "" }, colgroup, thead, tbody);
  return tbl;
}

function statusLabel(canonical) {
  return t("st_" + canonical) || canonical;
}

function wireMiddleClickPan() {
  let active = null;
  document.addEventListener("mousedown", (ev) => {
    if (ev.button !== 1) return;
    const box = ev.target.closest(".table-wrap, .scrollbox, pre.content");
    if (!box) return;
    ev.preventDefault();
    active = {
      box,
      x: ev.clientX,
      y: ev.clientY,
      sl: box.scrollLeft,
      st: box.scrollTop,
    };
    box.classList.add("is-panning");
  });
  window.addEventListener("mousemove", (ev) => {
    if (!active) return;
    active.box.scrollLeft = active.sl - (ev.clientX - active.x);
    active.box.scrollTop = active.st - (ev.clientY - active.y);
  });
  window.addEventListener("mouseup", () => {
    if (!active) return;
    active.box.classList.remove("is-panning");
    active = null;
  });
}

function closeContextMenu() {
  const menu = $("#ctx-menu");
  if (!menu) return;
  menu.hidden = true;
  menu.replaceChildren();
}

function showContextMenu(x, y, items) {
  const menu = $("#ctx-menu");
  if (!menu || !items.length) return;
  const nodes = items.map((item) => {
    if (item === "sep") return h("div", { class: "ctx-menu-sep" });
    return h(
      "button",
      {
        type: "button",
        class: "ctx-menu-btn" + (item.danger ? " danger" : ""),
        onclick: () => {
          closeContextMenu();
          Promise.resolve(item.action()).catch(report);
        },
      },
      item.label
    );
  });
  menu.replaceChildren(...nodes);
  menu.hidden = false;
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const left = Math.min(x, Math.max(8, vw - 210));
  const top = Math.min(y, Math.max(8, vh - nodes.length * 32 - 16));
  menu.style.left = `${left}px`;
  menu.style.top = `${top}px`;
}

function wireContextMenu() {
  document.addEventListener("click", (ev) => {
    if (!ev.target.closest("#ctx-menu")) closeContextMenu();
  });
  document.addEventListener("keydown", (ev) => {
    if (ev.key === "Escape") closeContextMenu();
  });
  document.addEventListener("contextmenu", (ev) => {
    const field = ev.target.closest("input, textarea");
    if (field && !field.readOnly && !field.disabled && field.type !== "checkbox" && field.type !== "radio") {
      ev.preventDefault();
      const start = field.selectionStart ?? 0;
      const end = field.selectionEnd ?? 0;
      const hasSel = end > start;
      const selected = hasSel ? field.value.slice(start, end) : field.value;
      showContextMenu(ev.clientX, ev.clientY, [
        { label: t("ctx_copy"), action: () => copyText(selected || "", "Copied.") },
        {
          label: t("ctx_cut"),
          action: async () => {
            if (!selected) return;
            await copyText(selected, "Cut.");
            if (hasSel) {
              field.setRangeText("", start, end, "end");
            } else {
              field.value = "";
            }
            field.dispatchEvent(new Event("input", { bubbles: true }));
          },
        },
        {
          label: t("ctx_paste"),
          action: async () => {
            if (!navigator.clipboard?.readText) {
              toast("Clipboard read requires browser permission or Ctrl+V.", true);
              return;
            }
            const clip = await navigator.clipboard.readText();
            if (typeof field.setRangeText === "function") {
              field.setRangeText(clip, start, end, "end");
            } else {
              field.value += clip;
            }
            field.dispatchEvent(new Event("input", { bubbles: true }));
          },
        },
        {
          label: t("ctx_select_all"),
          action: () => {
            field.focus();
            field.select();
          },
        },
        "sep",
        {
          label: t("ctx_clear_field"),
          danger: true,
          action: () => {
            field.value = "";
            field.dispatchEvent(new Event("input", { bubbles: true }));
            field.dispatchEvent(new Event("change", { bubbles: true }));
            field.focus();
          },
        },
      ]);
      return;
    }

    const row = ev.target.closest("tr[data-ctx-kind]");
    if (!row) return;
    ev.preventDefault();
    const kind = row.dataset.ctxKind;
    const id = row.dataset.ctxId;
    const label = row.dataset.ctxLabel || id;
    if (kind === "session") {
      showContextMenu(ev.clientX, ev.clientY, [
        { label: t("ctx_open"), action: () => { state.selectedSession = id; return loadMessages(id); } },
        { label: t("ctx_copy") + " session_id", action: () => copyText(id, "Copied session_id.") },
        "sep",
        { label: t("ctx_delete"), danger: true, action: () => deleteSession(id) },
      ]);
    } else if (kind === "block") {
      showContextMenu(ev.clientX, ev.clientY, [
        { label: t("ctx_open"), action: () => openMemory(id) },
        { label: t("ctx_copy") + " mem_id", action: () => copyText(id, "Copied mem_id.") },
        "sep",
        { label: t("ctx_delete"), danger: true, action: () => deleteBlock(id, false) },
      ]);
    } else if (kind === "fact") {
      const factObj = (state.facts || []).find((f) => String(f.id) === String(id)) || null;
      showContextMenu(ev.clientX, ev.clientY, [
        { label: t("ctx_inspect"), action: () => openTruthDetail(Number(id)) },
        { label: t("ctx_copy") + " subject", action: () => copyText(label, "Copied subject.") },
        "sep",
        { label: t("ctx_delete") + ` #${id}`, danger: true, action: () => deleteTruthFact(Number(id), factObj) },
      ]);
    } else if (kind === "kb") {
      showContextMenu(ev.clientX, ev.clientY, [
        { label: t("ctx_open"), action: () => { selectProject(id); activateTab("sessions"); } },
        { label: "Proxy/MCP ★", action: () => activateProxyProject(id) },
        { label: t("tab_graph"), action: () => openGraphFor(id) },
        { label: t("ctx_copy") + " slug", action: () => copyText(id, "Copied slug.") },
        "sep",
        { label: t("ctx_delete") + ` "${id}"`, danger: true, action: () => deleteKb(id) },
      ]);
    }
  });
}

function badge(text, cls, title) {
  return h("span", { class: "badge " + (cls || ""), title: title || `Status: ${text}` }, text);
}

function toast(message, isError) {
  const previous = $(".toast");
  if (previous) previous.remove();
  const node = h("div", { class: "toast" + (isError ? " error" : "") }, message);
  document.body.append(node);
  window.setTimeout(() => node.remove(), 5000);
}

function report(error) {
  toast(error && error.message ? error.message : String(error), true);
}

// ── formatting ─────────────────────────────────────────────────────────────

function num(value) {
  if (value === null || value === undefined || Number.isNaN(Number(value))) return "—";
  return nf.format(Number(value));
}

function compactTok(tokens) {
  const n = Number(tokens || 0);
  if (!Number.isFinite(n) || n <= 0) return "0";
  if (n >= 1000000) return (n / 1000000).toFixed(2) + "M";
  if (n >= 10000) return (n / 1000).toFixed(1) + "K";
  return nf.format(Math.round(n));
}

function savedTokensFromChars(chars) {
  return Math.round(Number(chars || 0) / 3.5);
}

function computeEffectiveSavedPct(
  totalPromptTokens,
  cumulativeSavedChars,
  uniqueSavedChars,
  uniqueOriginalChars
) {
  const promptTok = Number(totalPromptTokens || 0);
  const cumTok = savedTokensFromChars(cumulativeSavedChars);
  if (promptTok > 0 && cumTok > 0) {
    return (100 * cumTok) / (promptTok + cumTok);
  }
  const origChars = Number(uniqueOriginalChars || 0);
  const savedChars = Number(uniqueSavedChars || 0);
  return origChars > 0 ? (100 * savedChars) / origChars : 0;
}

function mb(bytes) {
  if (bytes === null || bytes === undefined || Number(bytes) < 0) return "—";
  return (Number(bytes) / 1048576).toFixed(1) + " MB";
}

function ms(value) {
  if (value === null || value === undefined || Number.isNaN(Number(value))) return "—";
  return Number(value).toFixed(2) + " ms";
}

function pct(value) {
  if (value === null || value === undefined || Number.isNaN(Number(value))) return "—";
  return Number(value).toFixed(1) + "%";
}

function pad2(n) {
  return String(n).padStart(2, "0");
}

function fmtTime(iso) {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return String(iso);
  const Y = d.getFullYear();
  const M = pad2(d.getMonth() + 1);
  const D = pad2(d.getDate());
  const H = pad2(d.getHours());
  const m = pad2(d.getMinutes());
  const s = pad2(d.getSeconds());
  if (state.dateFormat === "iso") {
    return `${Y}-${M}-${D} ${H}:${m}:${s}`;
  }
  if (state.dateFormat === "us") {
    return d.toLocaleString("en-US");
  }
  return `${D}/${M}/${Y} ${H}:${m}:${s}`;
}

function fmtCompactTime(iso) {
  if (!iso) return "—";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return String(iso);
  const now = new Date();
  const M = pad2(d.getMonth() + 1);
  const D = pad2(d.getDate());
  const H = pad2(d.getHours());
  const m = pad2(d.getMinutes());
  const sameDay =
    d.getFullYear() === now.getFullYear() &&
    d.getMonth() === now.getMonth() &&
    d.getDate() === now.getDate();
  if (sameDay) return `${H}:${m}`;
  if (d.getFullYear() === now.getFullYear()) {
    return state.dateFormat === "iso" || state.dateFormat === "us"
      ? `${M}-${D} ${H}:${m}`
      : `${D}/${M} ${H}:${m}`;
  }
  const yy = String(d.getFullYear()).slice(-2);
  return state.dateFormat === "iso" ? `${yy}-${M}-${D}` : `${D}/${M}/${yy}`;
}

function defaultSessionsLimitForRange(range) {
  return range === "all" || Number(range) >= 168 ? 200 : 100;
}

function effectiveSessionCompactions(session) {
  return Number(session?.folded_count || 0) > 0 ? Number(session?.compaction_count || 0) : 0;
}

function renderVersionBanner() {
  const banner = $("#version-banner");
  const ver = state.health?.version;
  if (!banner || !ver) return;
  const lastSeen = localStorage.getItem("last_seen_version");
  if (lastSeen === ver || state.versionBannerDismissed === ver) {
    banner.hidden = true;
    return;
  }
  const hadPriorLocalState =
    Boolean(lastSeen) ||
    Boolean(localStorage.getItem("sfoltire.project")) ||
    Boolean(localStorage.getItem("sfoltire.lang")) ||
    Boolean(localStorage.getItem("sfoltire.theme"));
  if (!hadPriorLocalState) {
    localStorage.setItem("last_seen_version", ver);
    banner.hidden = true;
    return;
  }
  banner.hidden = false;
  banner.replaceChildren(
    h(
      "div",
      { class: "row" },
      badge(`v${ver}`, "assistant"),
      h("span", {}, t("version_banner_text").replace("{{version}}", ver)),
      h(
        "a",
        {
          class: "link-btn",
          href: "https://github.com/jonidimo/sfoltire/blob/main/CHANGELOG.md",
          target: "_blank",
          rel: "noopener noreferrer",
        },
        t("version_banner_changelog")
      ),
      h(
        "a",
        {
          class: "link-btn",
          href: "https://github.com/jonidimo/sfoltire/releases",
          target: "_blank",
          rel: "noopener noreferrer",
        },
        t("version_banner_releases")
      )
    ),
    h(
      "button",
      {
        type: "button",
        class: "sm",
        onclick: () => {
          // Hide first so a storage failure (private mode, quota) never keeps
          // the banner on screen; persistence keeps it hidden across polls.
          banner.hidden = true;
          banner.replaceChildren();
          state.versionBannerDismissed = ver;
          try {
            localStorage.setItem("last_seen_version", ver);
          } catch (err) {
            console.warn("version banner: could not persist dismissal", err);
          }
        },
      },
      t("version_banner_dismiss")
    )
  );
}

function short(text, limit) {
  const value = text === null || text === undefined ? "" : String(text);
  return value.length > limit ? value.slice(0, limit) + "…" : value;
}

function shortEndpoint(urlStr, fallback) {
  if (!urlStr) return fallback || "";
  try {
    const u = new URL(urlStr);
    return u.host;
  } catch {
    return String(urlStr);
  }
}

// ── HTTP ───────────────────────────────────────────────────────────────────

async function rawRequest(path, opts) {
  const options = Object.assign({}, opts || {});
  const headers = Object.assign({}, options.headers || {});
  if (options.body && !headers["content-type"]) headers["content-type"] = "application/json";
  if (state.token) headers.authorization = "Bearer " + state.token;
  options.headers = headers;
  return fetch(path, options);
}

async function parseResponse(response) {
  const text = await response.text();
  let data = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = text;
  }
  if (!response.ok) {
    let message = response.statusText;
    if (data && data.error) message = data.error.message || JSON.stringify(data.error);
    else if (typeof data === "string" && data) message = data;
    const error = new Error(message || "request failed");
    error.status = response.status;
    throw error;
  }
  return data;
}

async function api(path, opts) {
  progressStart();
  markUpdating();
  try {
    let response = await rawRequest(path, opts);
    if (response.status === 401) {
      const token = window.prompt("API token (SFOLTIRE_API_TOKEN):");
      if (!token) throw new Error("unauthorized: missing token");
      state.token = token.trim();
      localStorage.setItem("sfoltire.token", state.token);
      response = await rawRequest(path, opts);
    }
    const data = await parseResponse(response);
    touchLive();
    return data;
  } finally {
    progressEnd();
  }
}

// ── status bar & live activity pulse ───────────────────────────────────────

function pill(label, detail, ok, title, onClick) {
  const tag = onClick ? "button" : "span";
  const props = {
    class: "sb-cell " + (ok ? "ok" : "bad"),
    title: title || "",
  };
  if (onClick) {
    props.type = "button";
    props.onclick = onClick;
  }
  return h(
    tag,
    props,
    h("span", { class: "dot" }),
    h("b", {}, label),
    h("span", {}, detail)
  );
}

function isGatewayBusy() {
  const act = state.health?.activity_summary;
  if (!act) return false;
  return Boolean(
    act.busy ||
      Number(act.active_requests || 0) > 0 ||
      Number(act.active_jobs || 0) > 0 ||
      Number(act.inflight_embed_batches || 0) > 0 ||
      Number(state.health?.embedding_pending_blocks || 0) > 0
  );
}

function renderActivityPill() {
  const btn = $("#activity-pill");
  const txt = $("#activity-pill-text");
  if (!btn || !txt || !state.health) return;
  const act = state.health.activity_summary || {};
  const emb = state.health.embedding || {};
  const pending = Number(state.health.embedding_pending_blocks || 0);
  const parts = [];
  if (Number(act.active_requests || 0) > 0) parts.push(`LLM (${act.active_requests})`);
  if (Number(act.active_jobs || 0) > 0) parts.push(`Jobs (${act.active_jobs})`);
  if (Number(act.inflight_embed_batches || 0) > 0) parts.push("Embed CPU");
  if (pending > 0) parts.push(`${num(pending)} pend`);

  const writes60 = Number(act.db_writes_60s || 0);
  const busy = isGatewayBusy();
  btn.classList.toggle("busy", busy);
  btn.classList.toggle("idle", !busy);
  if (busy) {
    const rss = emb.rss_mb ? ` · ${(Number(emb.rss_mb) / 1024).toFixed(2)} GB` : "";
    txt.textContent = `${t("working")}: ${parts.join(" · ")}${rss}`;
  } else {
    const rss = emb.rss_mb ? ` · ${(Number(emb.rss_mb) / 1024).toFixed(2)} GB` : "";
    const recent = writes60 > 0 ? ` · +${num(writes60)}/60s` : "";
    txt.textContent = `${t("idle")}${rss}${recent}`;
  }
  btn.title = writes60 > 0
    ? `Recent 60s writes: ${num(writes60)}${act.last_write_project ? " in " + act.last_write_project : ""}`
    : "Live gateway & CPU embedder status (click to open System & CPU)";
}

function effectiveMaxCtx() {
  return Number(
    state.health?.upstream?.max_ctx ||
      state.settings?.upstream_max_ctx ||
      state.settings?.detected_max_ctx ||
      131072
  );
}

// Per-session denominator: the session's real upstream context window (resolved
// per requested model by the gateway, persisted in sessions.max_ctx_tokens) when
// available, else the global default-upstream value. Fixes the wrong global
// "131.1K" shown on /u/<alias>/v1 sessions.
function sessionMaxCtx(session) {
  const per = Number(session?.max_ctx_tokens || 0);
  return per > 0 ? per : effectiveMaxCtx();
}

function activeContextSession() {
  const list = state.sessions || [];
  if (state.selectedSession) {
    const sel = list.find((s) => s.id === state.selectedSession);
    if (sel) return sel;
  }
  return list.find((s) => Number(s.last_prompt_tokens || 0) > 0) || list[0] || null;
}

function renderPills() {
  const health = state.health;
  const host = $("#status-pills");
  const ctxSess = activeContextSession();
  // Same denominator as the session card: the session's own max_ctx_tokens,
  // falling back to the global upstream.max_ctx only when unset.
  const effMaxCtx = sessionMaxCtx(ctxSess);
  const inUse = Number(ctxSess?.last_prompt_tokens || 0);
  const pillSig = {
    health,
    sel: state.selectedSession,
    inUse,
    peak: Number(ctxSess?.peak_prompt_tokens || 0),
    effMaxCtx,
  };
  if (!health || unchanged("pills", pillSig)) return;
  host.replaceChildren();

  const model = health.upstream_model || health.upstream?.model || "";
  const maxCtx = health.upstream?.max_ctx;
  const ctxLabel = maxCtx ? `${Math.round(maxCtx / 1024)}K` : "online";
  const upHost = shortEndpoint(health.upstream?.url, ":8080");
  host.append(
    pill(
      `LLM ${upHost}`,
      model ? ctxLabel : "offline",
      Boolean(model),
      (model
        ? `Upstream "${model}" at ${health.upstream?.url || ""}${maxCtx ? ` (max_ctx=${num(maxCtx)})` : ""}`
        : `Upstream at ${health.upstream?.url || ""} is unreachable`) +
        (model ? "\n(Click to open System & CPU)" : "\n(Click to configure in Settings)"),
      () => (model ? activateTab("system") : openSettingsModal().catch(report))
    )
  );

  const emb = health.embedding || {};
  const embHost = shortEndpoint(emb.url, ":8082");
  const embHealthy = Boolean(emb.ok) && !emb.last_error;
  const pendGlobal = Number(health.embedding_pending_blocks || 0);
  host.append(
    pill(
      `Embed ${embHost}`,
      emb.last_error
        ? `ERR (${num(emb.failed_batches || 1)})`
        : `${emb.dim || "?"}d${pendGlobal > 0 ? ` · ${num(pendGlobal)}p` : ""}`,
      embHealthy,
      [
        `Embedder at ${emb.url || ""} (${emb.device || "cpu"})`,
        `Resolved Model: ${emb.resolved_model || emb.model || "?"} (configured: ${emb.configured_model || "auto"} · family: ${emb.model_family || "?"})`,
        emb.space_signature ? `Vector Space Signature: ${emb.space_signature} -> PG halfvec(${emb.storage_dim || 1024})` : "",
        emb.rss_mb ? `RAM RSS: ${Number(emb.rss_mb).toFixed(1)} MB · Threads: ${emb.threads || "?"}` : "",
        emb.cache_entries != null ? `Cache: ${num(emb.cache_entries)} entries, ${num(emb.cache_hits)} hits` : "",
        emb.last_error ? `LAST ERROR: ${emb.last_error}` : "",
        `Global pending blocks across all KBs: ${num(health.embedding_pending_blocks)}`,
        "(Click to inspect CPU Embedder & Queues)",
      ]
        .filter(Boolean)
        .join("\n"),
      () => activateTab("system")
    )
  );

  host.append(
    pill(
      "PG",
      `:${health.db?.url_port || 5433} · ${mb(health.db_size_bytes)}`,
      Boolean(health.db?.ok),
      `PostgreSQL 17 + pgvector halfvec(1024) (${health.db?.url_masked || ""})\nConnections: ${num(health.db?.connections)} · Writes (60s): ${num(health.db?.writes_60s)}\n(Click to open Knowledge Bases)`,
      () => activateTab("kbs")
    )
  );

  const roots = health.active_flags?.watch_roots || [];
  host.append(
    pill(
      "Watch",
      String(roots.length),
      roots.length > 0,
      (roots.length
        ? roots.map((r) => `${r.project} → ${r.root}`).join("\n")
        : "No watch roots registered (--watch DIR)") + "\n(Click to manage Knowledge Bases)",
      () => activateTab("kbs")
    )
  );

  const wmPct = Number(health.active_flags?.refold_activate_pct ?? 0.45);
  const ctxRatio = effMaxCtx > 0 ? inUse / effMaxCtx : 0;
  const effCtxLabel = inUse > 0
    ? `${compactTok(inUse)}/${compactTok(effMaxCtx)} (${Math.round(ctxRatio * 100)}%)`
    : `0/${compactTok(effMaxCtx)}`;
  const realCompactions = Number(ctxSess?.folded_count || 0) > 0 ? Number(ctxSess?.compaction_count || 0) : 0;
  host.append(
    pill(
      "Ctx",
      effCtxLabel,
      ctxRatio < Math.max(wmPct, 0.85) || inUse === 0,
      (ctxSess
        ? [
            `Live session: ${ctxSess.id}`,
            `In use (prompt): ${num(inUse)} / ${num(effMaxCtx)} tok (${pct(ctxRatio * 100)})`,
            `KV cached: ${num(ctxSess.last_cached_tokens || 0)} tok`,
            `Session peak: ${num(ctxSess.peak_prompt_tokens || inUse)} tok`,
            `sfoltire compactions: ${num(realCompactions)}`,
          ].join("\n")
        : `Context ceiling: ${num(effMaxCtx)} tok`) + "\n(Click to view Live Context Trajectory)",
      () => {
        if (ctxSess?.id) {
          jumpToSession(ctxSess.project || currentProject(), ctxSess.id).catch(report);
        } else {
          activateTab("sessions");
        }
      }
    )
  );

  const synFiles = Number(health.syntax_error_files || 0);
  const synTotal = Number(health.syntax_errors || 0);
  host.append(
    pill(
      "Syntax",
      synFiles > 0 ? `${synFiles} (${synTotal})` : "0",
      synFiles === 0,
      (synFiles > 0
        ? `${num(synFiles)} indexed files currently carry tree-sitter syntax diagnostics (${num(synTotal)} errors total). Click to inspect in Graph.`
        : "tree-sitter AST syntax checker active across indexed project files (0 syntax errors).") +
        "\n(Click to open Graph / AST Inspector)",
      () => activateTab("graph")
    )
  );
}

function renderFlags() {
  const health = state.health;
  const host = $("#sb-flags-btn");
  if (!health || !host) return;
  const flags = health.active_flags || {};
  if (unchanged("flags", { flags, lang: state.lang })) return;
  const wm = `${Math.round(Number(flags.refold_activate_pct ?? 0.45) * 100)}→${Math.round(Number(flags.refold_low_pct ?? 0.25) * 100)}%`;
  const onOff = (v) => (v ? "ON" : "OFF");
  const label = $("#sb-flags-text");
  if (label) label.textContent = t("policies_label");
  host.title = [
    `ReFold: ${wm} (stride=${flags.refold_stride ?? "?"}, pending_max=${num(flags.pending_max_chars)}c, coordinated_epoch=${onOff(flags.coordinated_epoch)})`,
    `Admission crush: ${num(flags.admission_crush_chars ?? 4000)}c`,
    `Tail Truth & Live Pins: ${onOff(flags.tail_truth)}`,
    `Query + Graph guard: ${onOff(flags.query_guard)} (graph=${onOff(flags.query_guard_graph)})`,
    `Length rescue (stream & non-stream): ${onOff(flags.length_rescue)}`,
    `Contract & Semantic guard: ${onOff(flags.contract_guard !== false)}`,
    `Loop Break: ${onOff(flags.loop_break)}`,
    `Max Body: ${flags.max_body_mb || 512} MiB`,
    "(Click to configure in Settings)",
  ].join("\n");
}

function projectNames() {
  return state.projects.map((p) => p.project);
}

function currentProject() {
  if (state.project) return state.project;
  const configured = state.health?.project || "";
  if (configured && (!state.projects.length || projectNames().includes(configured))) {
    return configured;
  }
  return projectNames()[0] || configured;
}

function renderProjectSelect() {
  const select = $("#project-select");
  const list = state.projects.slice();
  const names = projectNames();
  if (!names.length && currentProject()) {
    list.push({ project: currentProject(), title: currentProject() });
  }
  const signature = list.map((p) => `${p.project}\u0001${p.title || ""}\u0001${p.blocks || 0}`).join("\u0000");
  if (state.projectSig !== signature) {
    select.replaceChildren(
      ...list.map((p) => {
        const label =
          p.title && p.title !== p.project
            ? `${p.project} — ${short(p.title, 38)} (${num(p.blocks)})`
            : `${p.project || "(default)"} (${num(p.blocks || 0)})`;
        return h("option", { value: p.project, title: p.description || "" }, label);
      })
    );
    state.projectSig = signature;
    syncCompareProjectOptions();
    syncGraphProjectOptions();
  }
  select.value = currentProject();
}

async function loadProjects() {
  const data = await api("/v1/projects");
  state.projects = data.projects || [];
  renderKnowledgeBases();
  syncCompareProjectOptions();
  syncGraphProjectOptions();
}

async function refreshStatus() {
  state.health = await api("/health");
  if (!state.langSyncedOnce && state.health?.ui_lang && I18N[state.health.ui_lang]) {
    state.lang = state.health.ui_lang;
    state.langSyncedOnce = true;
    applyI18n();
  }
  if (state.health?.date_format && !localStorage.getItem("sfoltire.dateFormat")) {
    state.dateFormat = state.health.date_format;
  }
  if (!state.projects.length || Date.now() - state.projectsAt > REFRESH_MS.projects) {
    await loadProjects();
    state.projectsAt = Date.now();
  }
  if (!state.project) state.project = currentProject();
  renderProjectSelect();
  renderVersionBanner();
  renderPills();
  renderActivityPill();
  renderFlags();
}

// ── sessions + deduplicated Saved (%) + blocks ─────────────────────────────

function renderSavedCell(session) {
  const savedChars = Number(session.saved_chars || 0);
  const folded = Number(session.folded_count || 0);
  if (savedChars <= 0) {
    const maxCtx = sessionMaxCtx(session);
    const peak = Number(session.peak_prompt_tokens || session.last_prompt_tokens || 0);
    const wmFrac = Number(state.health?.active_flags?.refold_activate_pct ?? 0.45);
    const wmPct = Math.round(wmFrac * 100);
    if (folded === 0 && maxCtx > 0 && peak < maxCtx * wmFrac) {
      const label = t("kv_safe").replace("{{pct}}", String(wmPct));
      const tip = t("kv_safe_tip").replace("{{pct}}", String(wmPct));
      return h("td", { class: "num", title: tip }, h("span", { class: "kv-pill" }, label));
    }
    return cell("0", "num muted");
  }
  const tokEst = savedTokensFromChars(savedChars);
  const liveTok = Number(session.last_prompt_tokens || session.peak_prompt_tokens || 0);
  const pctVal =
    liveTok > 0 && tokEst > 0
      ? (100 * tokEst) / (liveTok + tokEst)
      : Number(session.saved_pct || session.block_saved_pct || 0);
  const cumTok = savedTokensFromChars(session.cumulative_saved_chars || savedChars);
  const tip = [
    `Unique blocks folded: ${num(session.folded_count)}`,
    `Live-window reduction: ~${num(tokEst)} saved / (~${num(liveTok)} live + ~${num(tokEst)} saved) = ${pct(pctVal)}`,
    `Unique corpus saved: ${num(savedChars)} / ${num(session.original_chars || savedChars)} chars (${pct(session.block_saved_pct || pctVal)} block compression)`,
    `Multi-turn prefill avoided: ~${num(cumTok)} tok`,
  ].join("\n");
  return h(
    "td",
    { class: "num", title: tip },
    h("span", {}, `~${compactTok(tokEst)}`),
    h("span", { class: "saved-pct" }, `(${pct(pctVal)})`)
  );
}

function renderContextCell(session) {
  const maxCtx = sessionMaxCtx(session);
  const live = Number(session.last_prompt_tokens || 0);
  const peak = Number(session.peak_prompt_tokens || live);
  const cached = Number(session.last_cached_tokens || 0);
  const compactions = effectiveSessionCompactions(session);
  if (live <= 0) return cell("—", "num muted");
  const ratio = maxCtx > 0 ? Math.min(1, live / maxCtx) : 0;
  const pctVal = Math.round(ratio * 100);
  const wmPct = Number(state.health?.active_flags?.refold_activate_pct ?? 0.45);
  const fillClass = ratio >= 0.8 ? "bad" : ratio >= wmPct ? "warn" : "";
  const tipLines = [
    `In use (latest turn): ${num(live)} / ${num(maxCtx)} tok (${pctVal}%)`,
    `Latest KV cached: ${num(cached)} tok`,
    `Peak in session: ${num(peak)} tok`,
    `sfoltire compactions (⚡): ${num(compactions)}`,
  ];
  const line = h(
    "span",
    { class: "ctx-cell-line" },
    h("span", {}, `${compactTok(live)} (${pctVal}%)`),
    compactions > 0
      ? h("span", { class: "compaction-chip", title: t("compaction_tip") }, `⚡${num(compactions)}`)
      : null
  );
  const bar = h(
    "span",
    { class: "ctx-mini-bar" },
    h("i", { class: ("ctx-mini-fill " + fillClass).trim(), style: `width:${Math.max(3, pctVal)}%` })
  );
  return h("td", { class: "num", title: tipLines.join("\n") }, h("div", { class: "ctx-cell-wrap" }, line, bar));
}

function renderSessions() {
  const host = $("#sessions-table");
  const sig = {
    sessions: state.sessions,
    sel: state.selectedSession,
    maxCtx: effectiveMaxCtx(),
    trunc: state.sessionsTruncated,
    lim: state.sessionsLimit,
    lang: state.lang,
  };
  if (!state.sessions.length) {
    if (unchanged("sessions", sig)) return;
    host.replaceChildren(h("div", { class: "empty" }, t("no_sessions")));
    renderPills();
    renderSessionContextPanel();
    return;
  }
  if (unchanged("sessions", sig)) return;
  const rows = state.sessions.map((session) => {
    const fullTs = fmtTime(session.last_activity);
    const row = h(
      "tr",
      {
        class: "clickable" + (state.selectedSession === session.id ? " selected" : ""),
        "data-ctx-kind": "session",
        "data-ctx-id": session.id,
        title: `Session ${session.id} · Prompt Σ ${num(session.total_prompt_tokens)} tok · Cached ${num(session.total_cached_tokens)} tok (Right-click for actions)`,
      },
      h("td", { title: fullTs }, fmtCompactTime(session.last_activity)),
      h("td", { class: "mono model-cell cell-ellipsis", title: session.model || "" }, session.model || "—"),
      cell(num(session.message_count), "num"),
      renderContextCell(session),
      cell(pct(session.cache_hit_pct), "num"),
      cell(num(session.folded_count), "num"),
      renderSavedCell(session),
      cell(session.avg_tok_s == null ? "—" : Number(session.avg_tok_s).toFixed(1), "num"),
      cell(session.avg_ttft_ms == null ? "—" : Number(session.avg_ttft_ms).toFixed(0) + " ms", "num")
    );
    row.addEventListener("click", () => {
      state.selectedSession = session.id;
      $$("#sessions-table tbody tr").forEach((tr) => tr.classList.remove("selected"));
      row.classList.add("selected");
      renderPills();
      loadMessages(session.id).catch(report);
    });
    return row;
  });
  const tbl = table(
    ["updated", "model", "msgs", "context (live)", "cache", "folded", "saved (%)", "tok/s", "ttft"],
    rows,
    t("no_sessions"),
    [
      t("col_updated_tip"),
      t("col_model_tip"),
      t("col_msgs_tip"),
      t("col_ctx_tip"),
      t("col_cache_tip"),
      t("col_folded_tip"),
      t("col_saved_tip"),
      t("col_toks_tip"),
      t("col_ttft_tip"),
    ],
    "sessions"
  );
  tbl.classList.add("tbl-sessions");
  const activeLimit = state.sessionsLimit || defaultSessionsLimitForRange(state.sessionsRange);
  if (state.sessionsTruncated || state.sessions.length >= activeLimit) {
    const note = h(
      "div",
      { class: "sessions-trunc-note" },
      h(
        "span",
        { class: "muted" },
        t("sessions_truncated_note")
          .replace("{{count}}", num(state.sessions.length))
          .replace("{{limit}}", num(activeLimit))
      ),
      activeLimit < 500
        ? h(
            "button",
            {
              type: "button",
              class: "sm",
              onclick: () => {
                state.sessionsLimit = Math.min(500, activeLimit + 150);
                refreshSessions().catch(report);
              },
            },
            t("sessions_btn_load_more")
          )
        : null
    );
    host.replaceChildren(tbl, note);
  } else {
    host.replaceChildren(tbl);
  }
  renderPills();
  renderSessionContextPanel();
}

async function deleteSession(sessionId) {
  await api(`/v1/sessions/${encodeURIComponent(sessionId)}`, { method: "DELETE" });
  if (state.selectedSession === sessionId) {
    state.selectedSession = "";
    state.messages = [];
    renderMessages();
  }
  toast("Session deleted.");
  await refreshSessions();
}

async function clearSessions() {
  const days = Number($("#clear-days").value);
  const project = currentProject();
  if (days === 0) {
    const ok = window.confirm(
      `Delete every session in project "${project}"? Messages are removed with them.`
    );
    if (!ok) return;
  }
  const button = $("#clear-sessions");
  button.disabled = true;
  try {
    const data = await api("/v1/sessions/clear", {
      method: "POST",
      body: JSON.stringify({ project, older_than_days: days, all: days === 0 }),
    });
    toast(`Deleted ${num(data.deleted)} session(s).`);
    if (state.selectedSession) {
      state.selectedSession = "";
      state.messages = [];
      renderMessages();
    }
    await refreshSessions();
  } finally {
    button.disabled = false;
  }
}

async function refreshSessions() {
  const activeLimit = state.sessionsLimit || defaultSessionsLimitForRange(state.sessionsRange);
  const params = new URLSearchParams({ limit: String(activeLimit) });
  if (currentProject()) params.set("project", currentProject());
  if (state.sessionsRange && state.sessionsRange !== "all") {
    params.set("since_hours", state.sessionsRange);
  }
  const data = await api("/v1/sessions?" + params.toString());
  state.sessions = data.sessions || [];
  state.sessionsTruncated = Boolean(data.truncated) || state.sessions.length >= activeLimit;
  renderSessions();
}

function messageCard(message) {
  const head = h(
    "div",
    { class: "msg-head" },
    badge(message.role, message.role, `Message role: ${message.role}`),
    message.pruned
      ? badge("pruned", "pruned", "Content was folded out of the live request; full text stays in PostgreSQL")
      : null,
    h("span", { class: "muted" }, fmtTime(message.created_at)),
    message.prompt_tokens == null ? null : h("span", { class: "muted" }, `${num(message.prompt_tokens)} prompt`),
    message.cached_tokens == null ? null : h("span", { class: "muted" }, `${num(message.cached_tokens)} cached`),
    message.ttft_ms == null ? null : h("span", { class: "muted" }, `ttft ${num(message.ttft_ms)} ms`),
    message.tok_s == null ? null : h("span", { class: "muted" }, `${Number(message.tok_s).toFixed(1)} tok/s`)
  );

  if (message.role === "assistant" && (message.raw_content || "").startsWith("[tool_call:")) {
    head.insertBefore(
      badge("tool", "tool_call", "Assistant invoked tool(s) without visible prose text"),
      head.children[1] || null
    );
  }
  const rawContent = message.raw_content || "";
  const contentNode =
    message.role === "assistant" && !rawContent.trim()
      ? h("div", { class: "muted mono msg-empty-note" }, t("msg_no_visible_text"))
      : h("pre", { class: "content" }, rawContent);
  const card = h(
    "div",
    { class: "msg", "data-msg-id": String(message.id || "") },
    head,
    contentNode
  );

  if (message.reasoning) {
    card.append(
      h("details", {}, h("summary", {}, "reasoning"), h("pre", { class: "content" }, message.reasoning))
    );
  }

  const folded = Array.isArray(message.folded_blocks) ? message.folded_blocks : [];
  if (folded.length) {
    const stubs = h("div", { class: "stub" }, h("span", {}, `folded (${folded.length}):`));
    for (const entry of folded) {
      if (!entry || !entry.mem_id) continue;
      const entryPct =
        entry.original_chars > 0
          ? ` (-${((100 * Number(entry.saved_chars || 0)) / Number(entry.original_chars)).toFixed(0)}%)`
          : "";
      stubs.append(
        h(
          "button",
          {
            title: `${entry.mem_id} · ${entry.kind || "block"} ${entry.path || ""} · ${entry.reason || ""}${entryPct}`,
            onclick: () => openMemory(entry.mem_id).catch(report),
          },
          entry.mem_id
        )
      );
      stubs.append(h("span", {}, `${entry.kind || ""} ${entry.path || ""}${entryPct}`.trim()));
    }
    card.append(stubs);
  }
  return card;
}

function dedupMessages(messages) {
  const out = [];
  for (const message of messages) {
    const previous = out[out.length - 1];
    if (
      message.role === "user" &&
      previous &&
      previous.role === "user" &&
      (previous.raw_content || "") === (message.raw_content || "")
    ) {
      continue;
    }
    out.push(message);
  }
  return out;
}

function messageMatchesFilter(message) {
  if (state.msgRoleFilter && message.role !== state.msgRoleFilter) return false;
  if (state.msgOnlyPruned && !message.pruned) return false;
  const query = state.msgQuery.trim().toLowerCase();
  if (!query) return true;
  const foldedText = Array.isArray(message.folded_blocks)
    ? message.folded_blocks
        .map((entry) => `${entry?.mem_id || ""} ${entry?.kind || ""} ${entry?.path || ""}`)
        .join(" ")
    : "";
  const haystack = `${message.role || ""}\n${message.raw_content || ""}\n${message.reasoning || ""}\n${foldedText}`.toLowerCase();
  return haystack.includes(query);
}

function svgEl(tag, attrs = {}, ...children) {
  const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [key, val] of Object.entries(attrs)) {
    if (val != null) node.setAttribute(key, String(val));
  }
  for (const ch of children.flat()) {
    if (ch == null || ch === false) continue;
    node.append(typeof ch === "string" || typeof ch === "number" ? document.createTextNode(String(ch)) : ch);
  }
  return node;
}

function ctxKpi(label, val, sub, cls) {
  return h(
    "div",
    { class: "ctx-kpi" },
    h("div", { class: "ctx-kpi-label" }, label),
    h("div", { class: ("ctx-kpi-val " + (cls || "")).trim() }, val),
    sub ? h("div", { class: "ctx-kpi-sub" }, sub) : null
  );
}

let ctxChartResizeObs = null;
let ctxChartLastW = 0;

function ensureCtxChartObserver(host) {
  if (ctxChartResizeObs || typeof ResizeObserver === "undefined" || !host) return;
  let rafId = 0;
  ctxChartResizeObs = new ResizeObserver(() => {
    const w = Math.round(host.clientWidth || 0);
    if (w <= 0 || Math.abs(w - ctxChartLastW) < 6) return;
    if (rafId) cancelAnimationFrame(rafId);
    rafId = requestAnimationFrame(() => {
      rafId = 0;
      if (!host.hidden && state.selectedSession) renderSessionContextPanel();
    });
  });
  ctxChartResizeObs.observe(host);
}

function renderSessionContextPanel() {
  const host = $("#session-context-panel");
  if (!host) return;
  ensureCtxChartObserver(host);
  if (!state.selectedSession) {
    host.hidden = true;
    host.replaceChildren();
    return;
  }
  const sessMeta = (state.sessions || []).find((s) => s.id === state.selectedSession);
  const maxCtx = Math.max(1024, sessionMaxCtx(sessMeta));
  const flags = state.health?.active_flags || {};
  const highPct = Number(flags.refold_activate_pct ?? 0.45);
  const lowPct = Number(flags.refold_low_pct ?? 0.25);

  const turns = (state.messages || [])
    .filter((m) => m.role === "assistant" && Number(m.prompt_tokens || 0) > 0)
    .slice()
    .sort((a, b) => Number(a.id || 0) - Number(b.id || 0));

  const inUse = turns.length
    ? Number(turns[turns.length - 1].prompt_tokens || 0)
    : Number(sessMeta?.last_prompt_tokens || 0);
  const lastCached = turns.length
    ? Number(turns[turns.length - 1].cached_tokens || 0)
    : Number(sessMeta?.last_cached_tokens || 0);
  const peak = turns.length
    ? Math.max(...turns.map((m) => Number(m.prompt_tokens || 0)))
    : Number(sessMeta?.peak_prompt_tokens || inUse);

  if (inUse <= 0 && !turns.length) {
    host.hidden = true;
    host.replaceChildren();
    return;
  }

  let compactionCount = 0;
  const compactionIndices = new Set();
  const clientDropIndices = new Set();
  const sessionFolded = Number(sessMeta?.folded_count || 0);
  const allMsgsSorted = (state.messages || [])
    .slice()
    .sort((a, b) => Number(a.id || 0) - Number(b.id || 0));
  const turnHadSfoltireFold = (prevTurn, curTurn) => {
    if (sessionFolded <= 0) return false;
    const lo = Number(prevTurn?.id || 0);
    const hi = Number(curTurn?.id || 0);
    return allMsgsSorted.some((m) => {
      const mid = Number(m.id || 0);
      if (mid <= lo || mid > hi) return false;
      return Boolean(m.pruned) || (Array.isArray(m.folded_blocks) && m.folded_blocks.length > 0);
    });
  };
  for (let i = 1; i < turns.length; i++) {
    const prev = Number(turns[i - 1].prompt_tokens || 0);
    const cur = Number(turns[i].prompt_tokens || 0);
    if (prev - cur >= Math.max(2048, prev * 0.1)) {
      if (turnHadSfoltireFold(turns[i - 1], turns[i])) {
        compactionCount++;
        compactionIndices.add(i);
      } else {
        clientDropIndices.add(i);
      }
    }
  }
  if (sessMeta) {
    compactionCount = sessionFolded > 0
      ? Math.max(compactionCount, effectiveSessionCompactions(sessMeta))
      : 0;
  }

  const ratio = inUse / maxCtx;
  const pctInUse = (ratio * 100).toFixed(1);
  const headroom = Math.max(0, maxCtx - inUse);
  const cachePct = inUse > 0 ? ((100 * lastCached) / inUse).toFixed(1) : "0.0";
  const useClass = ratio >= 0.8 ? "bad-text" : ratio >= highPct ? "" : "ok-text";

  const kpis = h(
    "div",
    { class: "ctx-kpis" },
    ctxKpi("Live Context (In Use)", `${num(inUse)} tok`, `${pctInUse}% of ${compactTok(maxCtx)}`, useClass),
    ctxKpi("Free Headroom", `${num(headroom)} tok`, `Watermark: ${Math.round(highPct * 100)}% → ${Math.round(lowPct * 100)}%`),
    ctxKpi("Last KV Cached", `${num(lastCached)} tok`, `${cachePct}% of live prompt`),
    ctxKpi("Session Peak", `${num(peak)} tok`, `${((100 * peak) / maxCtx).toFixed(1)}% max seen`),
    ctxKpi("Compactions (⚡)", `${num(compactionCount)}`, turns.length ? `Over ${turns.length} LLM turns` : "From DB telemetry")
  );

  const head = h(
    "div",
    { class: "ctx-panel-head" },
    h("b", {}, "Live Context Window & KV Cache Trajectory"),
    h("span", { class: "muted mono" }, short(state.selectedSession, 36))
  );

  host.hidden = false;
  host.replaceChildren(head, kpis);

  if (turns.length >= 1) {
    const hostW = Math.round(host.clientWidth || 0);
    ctxChartLastW = hostW;
    const W = Math.max(420, hostW > 40 ? hostW - 26 : 560);
    const H = 175;
    const padL = 50;
    const padR = 16;
    const padT = 16;
    const padB = 24;
    const plotW = W - padL - padR;
    const plotH = H - padT - padB;
    const yCeil = Math.max(maxCtx, Math.round(peak * 1.05));
    const xAt = (i) =>
      turns.length === 1 ? padL + plotW / 2 : padL + (i / (turns.length - 1)) * plotW;
    const yAt = (tok) =>
      padT + plotH - (Math.max(0, Math.min(yCeil, tok)) / yCeil) * plotH;

    const svg = svgEl("svg", {
      class: "ctx-chart",
      viewBox: `0 0 ${W} ${H}`,
      role: "img",
      "aria-label": "Context window usage trajectory across turns",
    });

    const addGuide = (val, label, stroke, dash) => {
      if (val <= 0 || val > yCeil) return;
      const y = yAt(val).toFixed(1);
      svg.append(
        svgEl("line", {
          x1: padL,
          x2: W - padR,
          y1: y,
          y2: y,
          stroke,
          "stroke-width": 1,
          "stroke-dasharray": dash || "4 3",
          opacity: "0.75",
        }),
        svgEl(
          "text",
          { x: 4, y: Number(y) + 3, fill: stroke, "font-size": 9.5, "font-family": "ui-monospace, monospace" },
          label
        )
      );
    };
    addGuide(maxCtx, compactTok(maxCtx), "var(--bad)", "5 3");
    addGuide(maxCtx * highPct, `${Math.round(highPct * 100)}%`, "var(--warn)", "4 4");
    addGuide(maxCtx * lowPct, `${Math.round(lowPct * 100)}%`, "var(--good)", "2 4");
    svg.append(
      svgEl("line", {
        x1: padL,
        x2: W - padR,
        y1: padT + plotH,
        y2: padT + plotH,
        stroke: "var(--line)",
        "stroke-width": 1,
      })
    );

    if (turns.length >= 2) {
      const areaPts = [`${xAt(0).toFixed(1)},${(padT + plotH).toFixed(1)}`];
      const cacheLinePts = [];
      for (let i = 0; i < turns.length; i++) {
        const cTok = Number(turns[i].cached_tokens || 0);
        const ptStr = `${xAt(i).toFixed(1)},${yAt(cTok).toFixed(1)}`;
        areaPts.push(ptStr);
        cacheLinePts.push(ptStr);
      }
      areaPts.push(`${xAt(turns.length - 1).toFixed(1)},${(padT + plotH).toFixed(1)}`);
      svg.append(
        svgEl("polygon", {
          points: areaPts.join(" "),
          fill: "var(--good)",
          "fill-opacity": "0.30",
        }),
        svgEl("polyline", {
          points: cacheLinePts.join(" "),
          fill: "none",
          stroke: "var(--good)",
          "stroke-width": 1.6,
          "stroke-dasharray": "4 2",
          "stroke-linejoin": "round",
        })
      );

      const linePts = turns
        .map((m, i) => `${xAt(i).toFixed(1)},${yAt(Number(m.prompt_tokens || 0)).toFixed(1)}`)
        .join(" ");
      svg.append(
        svgEl("polyline", {
          points: linePts,
          fill: "none",
          stroke: "var(--accent-2)",
          "stroke-width": 2.2,
          "stroke-linejoin": "round",
        })
      );
    }

    for (let i = 0; i < turns.length; i++) {
      const m = turns[i];
      const pt = Number(m.prompt_tokens || 0);
      const ct = Number(m.cached_tokens || 0);
      const cx = xAt(i).toFixed(1);
      const cy = yAt(pt).toFixed(1);
      const isCompact = compactionIndices.has(i);
      const isClientDrop = clientDropIndices.has(i);
      const prevPt = i > 0 ? Number(turns[i - 1].prompt_tokens || 0) : pt;
      const delta = i > 0 ? pt - prevPt : pt;
      const deltaLabel = i > 0 ? `${delta >= 0 ? "+" : ""}${num(delta)} tok` : "initial";

      if (isCompact) {
        svg.append(
          svgEl("line", {
            x1: cx,
            x2: cx,
            y1: padT,
            y2: padT + plotH,
            stroke: "var(--accent)",
            "stroke-width": 1.2,
            "stroke-dasharray": "2 2",
          }),
          svgEl(
            "text",
            {
              x: cx,
              y: padT + 9,
              "text-anchor": "middle",
              fill: "var(--accent)",
              "font-size": 10.5,
            },
            "⚡"
          )
        );
      }

      const dot = svgEl(
        "circle",
        {
          class: "ctx-dot",
          cx,
          cy,
          r: isCompact ? 4.5 : i === turns.length - 1 ? 4.2 : 2.8,
          fill: isCompact ? "var(--accent)" : i === turns.length - 1 ? "var(--warn)" : "var(--accent-2)",
          stroke: "var(--panel)",
          "stroke-width": 1,
        },
        svgEl(
          "title",
          {},
          `Turn #${i + 1} (${fmtTime(m.created_at)})\nPrompt: ${num(pt)} / ${num(maxCtx)} tok (${((100 * pt) / maxCtx).toFixed(1)}%)\nKV Cached: ${num(ct)} tok (${pt > 0 ? ((100 * ct) / pt).toFixed(1) : "0.0"}%)\nΔ vs prev: ${deltaLabel}${isCompact ? "\n⚡ sfoltire compaction" : isClientDrop ? `\n↓ client drop (${t("client_drop_tip")})` : ""}`
        )
      );
      if (m.id != null) {
        dot.addEventListener("click", () => {
          const el = $(`#messages .msg[data-msg-id="${String(m.id)}"]`);
          if (el) el.scrollIntoView({ behavior: "smooth", block: "center" });
        });
      }
      svg.append(dot);
    }

    svg.append(
      svgEl(
        "text",
        { x: padL, y: H - 5, fill: "var(--muted)", "font-size": 9.5, "font-family": "ui-monospace, monospace" },
        `Turn 1 (${fmtTime(turns[0].created_at)})`
      ),
      svgEl(
        "text",
        {
          x: W - padR,
          y: H - 5,
          "text-anchor": "end",
          fill: "var(--muted)",
          "font-size": 9.5,
          "font-family": "ui-monospace, monospace",
        },
        `Turn ${turns.length} (${compactTok(inUse)} live)`
      )
    );

    const promptSwatch = svgEl(
      "svg",
      { width: 14, height: 10, viewBox: "0 0 14 10", "aria-hidden": "true" },
      svgEl("line", { x1: 1, y1: 5, x2: 13, y2: 5, stroke: "var(--accent-2)", "stroke-width": 2.2 })
    );
    const cacheSwatch = svgEl(
      "svg",
      { width: 10, height: 10, viewBox: "0 0 10 10", "aria-hidden": "true" },
      svgEl("rect", {
        x: 0.75,
        y: 0.75,
        width: 8.5,
        height: 8.5,
        rx: 1.5,
        fill: "var(--good)",
        "fill-opacity": "0.35",
        stroke: "var(--good)",
        "stroke-width": 1.2,
      })
    );
    const legend = h(
      "div",
      { class: "ctx-legend" },
      h("span", { class: "ctx-legend-item" }, promptSwatch, "Prompt Tokens (In Use)"),
      h("span", { class: "ctx-legend-item" }, cacheSwatch, "KV Cached Tokens"),
      h("span", { class: "ctx-legend-item" }, "⚡ sfoltire Compaction (click dot to jump)")
    );
    host.append(h("div", { class: "ctx-chart-wrap" }, svg), legend);
  }
}

function renderMessages(preserveScroll) {
  const host = $("#messages");
  const countNode = $("#msg-count");
  const scroll = preserveScroll ? host.scrollTop : 0;
  renderSessionContextPanel();
  if (!state.selectedSession) {
    if (countNode) countNode.textContent = "";
    host.replaceChildren(h("div", { class: "muted" }, t("select_session")));
    return;
  }
  const deduped = dedupMessages(state.messages || []);
  const filtered = deduped.filter(messageMatchesFilter);
  const selectedMeta = (state.sessions || []).find((s) => s.id === state.selectedSession);
  const rawLoaded = (state.messages || []).length;
  const totalInDb = Number(selectedMeta?.message_count || 0);
  const truncatedByLimit = totalInDb > rawLoaded && rawLoaded >= 500;
  if (countNode) {
    if (filtered.length !== deduped.length) {
      countNode.textContent = truncatedByLimit
        ? `(${num(filtered.length)} / ${num(deduped.length)} · ${num(totalInDb)})`
        : `(${num(filtered.length)} / ${num(deduped.length)})`;
    } else if (truncatedByLimit) {
      countNode.textContent = `(${num(deduped.length)} / ${num(totalInDb)})`;
    } else {
      countNode.textContent = `(${num(deduped.length)})`;
    }
  }
  host.replaceChildren();
  if (!deduped.length) {
    host.append(h("div", { class: "empty" }, "No messages in this session."));
    return;
  }
  if (!filtered.length) {
    host.append(h("div", { class: "empty" }, "No messages match the current filter."));
    return;
  }
  for (const message of filtered) {
    host.append(messageCard(message));
  }
  if (preserveScroll) host.scrollTop = scroll;
}

async function loadMessages(sessionId, quiet) {
  const host = $("#messages");
  if (!quiet) host.replaceChildren(h("div", { class: "muted" }, "Loading…"));
  const data = await api(`/v1/sessions/${encodeURIComponent(sessionId)}/messages?limit=500`);
  const messages = data.messages || [];
  if (quiet && unchanged("messages:" + sessionId, messages)) return;
  state.messages = messages;
  renderMessages(Boolean(quiet));
}

function downloadFile(filename, content, mimeType) {
  const blob = new Blob([content], { type: mimeType });
  const url = URL.createObjectURL(blob);
  const link = h("a", { href: url, download: filename });
  document.body.append(link);
  link.click();
  link.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function safeSlug(text) {
  return (
    String(text || "default")
      .replace(/[^a-zA-Z0-9._-]+/g, "-")
      .replace(/^-+|-+$/g, "") || "default"
  );
}

function sessionToMarkdown(session, messages) {
  const ordered = messages.slice().reverse();
  const tokSaved = savedTokensFromChars(session?.saved_chars || 0);
  const lines = [
    `# sfoltire Session Export`,
    "",
    `- **Session ID**: \`${session?.id || state.selectedSession}\``,
    `- **Project**: \`${session?.project || currentProject()}\``,
    `- **Model**: \`${session?.model || "unknown"}\``,
    `- **Exported**: ${new Date().toISOString()}`,
  ];
  if (session) {
    lines.push(
      `- **Messages**: ${num(session.message_count)}`,
      `- **Prompt tokens**: ${num(session.total_prompt_tokens)}`,
      `- **Cached tokens**: ${num(session.total_cached_tokens)} (${pct(session.cache_hit_pct)})`,
      `- **Unique folded blocks**: ${num(session.folded_count)}`,
      `- **Saved (deduplicated)**: ~${num(tokSaved)} tok / ${num(session.saved_chars)} chars (${pct(session.saved_pct)})`,
      `- **Avg tok/s**: ${session.avg_tok_s == null ? "—" : Number(session.avg_tok_s).toFixed(1)}`,
      `- **Avg TTFT**: ${session.avg_ttft_ms == null ? "—" : Number(session.avg_ttft_ms).toFixed(0) + " ms"}`
    );
  }
  lines.push("", "---", "");
  ordered.forEach((msg, index) => {
    const meta = [fmtTime(msg.created_at)];
    if (msg.pruned) meta.push("pruned");
    if (msg.prompt_tokens != null) meta.push(`prompt=${msg.prompt_tokens}`);
    if (msg.cached_tokens != null) meta.push(`cached=${msg.cached_tokens}`);
    if (msg.ttft_ms != null) meta.push(`ttft=${msg.ttft_ms}ms`);
    if (msg.tok_s != null) meta.push(`tok_s=${Number(msg.tok_s).toFixed(1)}`);
    lines.push(`## ${index + 1}. ${msg.role} (${meta.join(" · ")})`, "");
    lines.push("```text", msg.raw_content || "", "```", "");
    if (msg.reasoning) {
      lines.push("<details><summary>Reasoning</summary>", "", "```text", msg.reasoning, "```", "", "</details>", "");
    }
    if (Array.isArray(msg.folded_blocks) && msg.folded_blocks.length) {
      lines.push("**Folded blocks:**", "");
      for (const entry of msg.folded_blocks) {
        if (!entry || !entry.mem_id) continue;
        lines.push(
          `- \`${entry.mem_id}\` (${entry.kind || "block"}${entry.path ? ` \`${entry.path}\`` : ""}` +
            `${entry.reason ? `, reason=${entry.reason}` : ""}` +
            `${entry.saved_chars != null ? `, saved_chars=${entry.saved_chars}` : ""})`
        );
      }
      lines.push("");
    }
  });
  return lines.join("\n");
}

async function exportSession(format) {
  if (!state.selectedSession) {
    toast("Select a session first.", true);
    return;
  }
  const sessionId = state.selectedSession;
  const data = await api(`/v1/sessions/${encodeURIComponent(sessionId)}/messages?limit=1000`);
  const messages = data.messages || [];
  const session = state.sessions.find((item) => item.id === sessionId) || {
    id: sessionId,
    project: currentProject(),
  };
  const projectSlug = safeSlug(session.project || currentProject());
  const shortId = String(sessionId).slice(0, 8);
  if (format === "json") {
    downloadFile(
      `sfoltire-session-${projectSlug}-${shortId}.json`,
      JSON.stringify(
        { exported_at: new Date().toISOString(), project: session.project || currentProject(), session, messages },
        null,
        2
      ),
      "application/json;charset=utf-8"
    );
    toast("Exported session JSON.");
  } else {
    downloadFile(
      `sfoltire-session-${projectSlug}-${shortId}.md`,
      sessionToMarkdown(session, messages),
      "text/markdown;charset=utf-8"
    );
    toast("Exported session Markdown.");
  }
}

async function generateReport() {
  const button = $("#generate-report");
  button.disabled = true;
  try {
    const project = currentProject();
    const sessionParams = new URLSearchParams({ limit: "50" });
    if (project) sessionParams.set("project", project);
    const truthParams = new URLSearchParams({ limit: "200" });
    if (project) truthParams.set("project", project);

    const [health, projectsData, sessionsData, truthData] = await Promise.all([
      api("/health"),
      api("/v1/projects"),
      api("/v1/sessions?" + sessionParams.toString()),
      api("/v1/truth?" + truthParams.toString()),
    ]);

    const projects = projectsData.projects || [];
    const sessions = sessionsData.sessions || [];
    const facts = truthData.facts || [];
    const totalPrompt = sessions.reduce((acc, s) => acc + Number(s.total_prompt_tokens || 0), 0);
    const totalCached = sessions.reduce((acc, s) => acc + Number(s.total_cached_tokens || 0), 0);
    const totalFolded = sessions.reduce((acc, s) => acc + Number(s.folded_count || 0), 0);
    const totalSavedChars = sessions.reduce((acc, s) => acc + Number(s.saved_chars || 0), 0);
    const totalOrigChars = sessions.reduce((acc, s) => acc + Number(s.original_chars || 0), 0);
    const totalCumChars = sessions.reduce((acc, s) => acc + Number(s.cumulative_saved_chars || 0), 0);
    const overallKv = totalPrompt > 0 ? (100 * totalCached) / totalPrompt : 0;
    const cumSavedTok = savedTokensFromChars(totalCumChars);
    const overallSavedPct = computeEffectiveSavedPct(
      totalPrompt,
      totalCumChars,
      totalSavedChars,
      totalOrigChars
    );

    const lines = [
      `# sfoltire Gateway Report`,
      "",
      `- **Generated**: ${new Date().toISOString()}`,
      `- **Selected project**: \`${project || "(default)"}\``,
      `- **Gateway version**: ${health.version || "unknown"}`,
      `- **Upstream model**: \`${health.upstream_model || health.upstream?.model || "offline"}\` (${health.upstream?.url || ""})`,
      `- **Embedder**: ${health.embedding?.ok ? "ok" : "unavailable"} (${health.embedding?.dim || "?"}d -> halfvec(1024), RSS ${health.embedding?.rss_mb ? Number(health.embedding.rss_mb).toFixed(1) + " MB" : "n/a"})`,
      "",
      "## Knowledge Bases Overview",
      "",
      "| Project | Kind | Blocks | Embeddings | Graph Edges | Truth Facts | Sessions |",
      "| --- | --- | ---: | ---: | ---: | ---: | ---: |",
      ...projects.map(
        (p) =>
          `| \`${p.project}\` | ${p.source_kind} | ${num(p.blocks)} | ${num(p.embeddings)} | ${num(p.edges)} | ${num(p.truth_facts)} | ${num(p.sessions || 0)} |`
      ),
      "",
      "## Recent Sessions & Deduplicated Savings",
      "",
      `- **Sessions counted**: ${sessions.length}`,
      `- **Total prompt tokens**: ${num(totalPrompt)}`,
      `- **Total cached tokens**: ${num(totalCached)} (${overallKv.toFixed(1)}%)`,
      `- **Unique folded blocks**: ${num(totalFolded)}`,
      `- **Unique saved corpus**: ~${num(savedTokensFromChars(totalSavedChars))} tok (${num(totalSavedChars)} chars)`,
      `- **Multi-turn prefill tokens avoided**: ~${num(cumSavedTok)} tok (${overallSavedPct.toFixed(1)}%)`,
      "",
    ];

    if (sessions.length) {
      lines.push(
        "| Updated | Model | Msgs | Prompt Tok | KV % | Unique Folded | Saved Tok (%) | Avg tok/s |",
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |"
      );
      for (const s of sessions) {
        lines.push(
          `| ${fmtTime(s.last_activity)} | \`${s.model}\` | ${num(s.message_count)} | ${num(s.total_prompt_tokens)} | ` +
            `${pct(s.cache_hit_pct)} | ${num(s.folded_count)} | ~${num(savedTokensFromChars(s.saved_chars))} (${pct(s.saved_pct)}) | ` +
            `${s.avg_tok_s == null ? "—" : Number(s.avg_tok_s).toFixed(1)} |`
        );
      }
      lines.push("");
    }

    lines.push("## Truth Ledger & Blackboard Entries", "");
    if (!facts.length) {
      lines.push("_No truth facts recorded for this project._", "");
    } else {
      lines.push(
        "| ID | Status | Subject | Predicate | Author | Value | Created |",
        "| ---: | --- | --- | --- | --- | --- | --- |"
      );
      for (const f of facts) {
        const val = short(valueText(f.value_json).replace(/\|/g, "\\|").replace(/\n/g, " "), 90);
        const adj =
          f.adjudication_state === "CONTESTED" || f.adjudication_state === "CONSENSUS_SUPPORTED"
            ? f.adjudication_state
            : f.truth_status;
        const tier = formatEvidenceTier(f.evidence_tier);
        const tierSuffix = tier ? ` (${tier})` : "";
        lines.push(
          `| ${f.id} | ${adj}${tierSuffix} | \`${f.subject}\` | \`${f.predicate}\` | ${f.author_agent || "—"} | ${val} | ${fmtTime(f.created_at)} |`
        );
      }
      lines.push("");
    }

    const stamp = new Date().toISOString().slice(0, 10);
    downloadFile(
      `sfoltire-report-${safeSlug(project)}-${stamp}.md`,
      lines.join("\n"),
      "text/markdown;charset=utf-8"
    );
    toast("Generated Markdown report.");
  } catch (error) {
    report(error);
  } finally {
    button.disabled = false;
  }
}

async function copyText(text, okMessage) {
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(text);
    } else {
      const area = h("textarea", { value: text });
      area.style.position = "fixed";
      area.style.opacity = "0";
      document.body.append(area);
      area.select();
      document.execCommand("copy");
      area.remove();
    }
    toast(okMessage || "Copied to clipboard.");
  } catch (error) {
    report(error);
  }
}

async function deleteBlock(memId, closeModalAfter) {
  const ok = window.confirm(
    `Delete memory block ${memId}?\n\nWatched 'read' file blocks re-index on next file edit; folded chat blocks are permanently deleted.`
  );
  if (!ok) return;
  await api(`/v1/blocks/${encodeURIComponent(memId)}`, { method: "DELETE" });
  if (closeModalAfter) $("#modal-root").replaceChildren();
  toast(`Deleted ${memId}.`);
  await Promise.all([refreshBlocks(), refreshStatus()]);
}

function renderBlocks() {
  const host = $("#blocks-table");
  if (unchanged("blocks", state.blocks)) return;
  if (!state.blocks.length) {
    host.replaceChildren(h("div", { class: "empty" }, t("no_blocks")));
    return;
  }
  const rows = state.blocks.map((block) => {
    const where = block.symbol ? `${block.path} :: ${block.symbol}` : block.path || block.mem_id;
    const summaryPreview = short((block.folded_summary || "").replace(/\s+/g, " ").trim(), 280);
    const embLabel = block.has_embedding ? `${block.embedding_dim || 1024}d` : "no";
    const tip = [
      `${block.mem_id} (${block.source_kind})`,
      `lines ${block.line_start}-${block.line_end} · ${num(block.char_len)} chars · emb: ${embLabel}`,
      summaryPreview || "(no summary)",
      "(Right-click for actions / delete)",
    ].join("\n");
    const row = h(
      "tr",
      {
        class: "clickable",
        "data-ctx-kind": "block",
        "data-ctx-id": block.mem_id,
        title: tip,
      },
      cell(block.source_kind, "mono"),
      h("td", { class: "mono cell-ellipsis", title: where }, where),
      cell(`${block.line_start}-${block.line_end}`, "num"),
      cell(num(block.char_len), "num"),
      cell(embLabel, "num mono"),
      cell(fmtTime(block.created_at))
    );
    row.addEventListener("click", () => {
      openMemory(block.mem_id).catch(report);
    });
    return row;
  });
  host.replaceChildren(
    table(["kind", "path / symbol", "lines", "chars", "emb", "created"], rows, t("no_blocks"), null, "blocks")
  );
}

async function refreshBlocks() {
  const params = new URLSearchParams({ project: currentProject(), limit: "50" });
  const kind = $("#block-kind").value;
  if (kind) params.set("kind", kind);
  const data = await api("/v1/blocks?" + params.toString());
  state.blocks = data.blocks || [];
  renderBlocks();
}

function metaList(entries) {
  return h(
    "div",
    { class: "meta" },
    ...entries
      .filter(([, value]) => value !== null && value !== undefined)
      .map(([label, value]) => h("div", {}, h("b", {}, label + ": "), String(value)))
  );
}

async function openMemory(memId) {
  const block = await api("/v1/memory/" + encodeURIComponent(memId));
  const raw = block.raw_content || "";
  const actions = h(
    "div",
    { class: "modal-actions" },
    h(
      "button",
      { type: "button", onclick: () => copyText(raw, "Copied raw_content.") },
      "Copy raw_content"
    ),
    h(
      "button",
      { type: "button", onclick: () => copyText(memId, "Copied mem_id.") },
      "Copy mem_id"
    ),
    h(
      "button",
      { type: "button", class: "danger", onclick: () => deleteBlock(memId, true).catch(report) },
      "Delete block"
    )
  );
  const body = h(
    "div",
    {},
    metaList([
      ["project", block.project],
      ["kind", block.source_kind],
      ["path", block.path],
      ["symbol", block.symbol],
      ["lines", `${block.line_start}-${block.line_end}`],
      ["chars", num(raw.length)],
      ["priority", Number(block.priority).toFixed(3)],
      ["created", fmtTime(block.created_at)],
    ]),
    actions,
    h("h3", {}, "folded_summary"),
    h("pre", { class: "content" }, block.folded_summary || ""),
    h("h3", {}, "raw_content"),
    h("pre", { class: "content" }, raw)
  );
  openModal(memId, body);
}

function watchRootFor(project) {
  const roots = state.health?.active_flags?.watch_roots || [];
  const match = roots.find((root) => root.project === project);
  if (match) return match.root;
  const kb = state.projects.find((p) => p.project === project);
  if (kb && kb.root_path) return kb.root_path;
  return roots[0] ? roots[0].root : null;
}

async function reindexProject() {
  const project = currentProject();
  const root = watchRootFor(project);
  if (!root) {
    toast(`No root_path registered for project "${project}".`, true);
    return;
  }
  const button = $("#reindex-project");
  button.disabled = true;
  try {
    const reportData = await api("/v1/index", {
      method: "POST",
      body: JSON.stringify({ root, project, embed: true, prune: false }),
    });
    openModal(
      `Re-index ${project}`,
      h(
        "div",
        {},
        metaList([
          ["root", root],
          ["files", num(reportData.files)],
          ["symbols", num(reportData.symbols)],
          ["blocks", num(reportData.blocks)],
          ["edges", num(reportData.edges)],
          ["embedded", num(reportData.embedded)],
          ["elapsed", ms(reportData.elapsed_ms)],
        ])
      )
    );
    await Promise.all([refreshBlocks(), refreshStatus()]);
  } catch (error) {
    report(error);
  } finally {
    button.disabled = false;
  }
}

// ── search ─────────────────────────────────────────────────────────────────

function signalRows(hit, maxima) {
  const host = h("div", { class: "signals" });
  for (const key of ["fts", "trgm", "vector", "ppr"]) {
    const value = hit.signals ? hit.signals[key] : null;
    const max = maxima[key] || 0;
    const ratio = value !== null && value !== undefined && max > 0 ? Math.min(1, value / max) : 0;
    host.append(
      h(
        "div",
        { class: "signal" },
        h("span", {}, key),
        h("div", { class: "bar" }, h("i", { style: `width:${(ratio * 100).toFixed(1)}%` })),
        h("span", { class: "val" }, value === null || value === undefined ? "—" : Number(value).toFixed(4))
      )
    );
  }
  return host;
}

function renderHits(hits, truthFacts, quiet) {
  const host = $("#search-results");
  if (quiet && unchanged("hits", { hits, truthFacts })) return;
  host.replaceChildren();
  const facts = Array.isArray(truthFacts) ? truthFacts : [];
  if (facts.length) {
    host.append(
      h(
        "article",
        { class: "hit truth-banner" },
        h(
          "div",
          { class: "hit-head" },
          badge("VERIFIED_TRUE", "assistant"),
          h("strong", {}, `Active Blackboard Facts (${facts.length})`)
        ),
        ...facts.map((fact) =>
          h(
            "div",
            { class: "truth-fact-row" },
            h("span", { class: "mono" }, fact.subject),
            h("span", { class: "muted mono" }, fact.predicate),
            h("span", { class: "mono" }, "= " + short(valueText(fact.value_json), 180)),
            fact.author_agent ? badge(fact.author_agent, "", "Author agent") : null
          )
        )
      )
    );
  }
  if (!hits.length) {
    host.append(h("div", { class: "panel empty" }, "No hits."));
    return;
  }

  const maxima = { fts: 0, trgm: 0, vector: 0, ppr: 0 };
  for (const hit of hits) {
    for (const key of Object.keys(maxima)) {
      const value = hit.signals ? hit.signals[key] : 0;
      if (typeof value === "number" && value > maxima[key]) maxima[key] = value;
    }
  }

  for (const hit of hits) {
    const where = hit.symbol ? `${hit.path} :: ${hit.symbol}` : hit.path || hit.mem_id;
    const isStale = Boolean(hit.truth_status && hit.truth_status !== "VERIFIED_TRUE");
    host.append(
      h(
        "article",
        { class: "hit" + (isStale ? " stale" : "") },
        h(
          "div",
          { class: "hit-head" },
          h("span", { class: "score" }, `RRF ${Number(hit.score).toFixed(4)}`),
          badge(hit.source_kind, hit.source_kind),
          hit.truth_status
            ? h("span", { class: "status-chip " + hit.truth_status, title: hit.truth_note || "" }, hit.truth_status)
            : null,
          h("span", { class: "where" }, where),
          h("span", { class: "muted" }, `lines ${hit.line_start}-${hit.line_end}`)
        ),
        h("pre", { class: "content excerpt" }, hit.excerpt || ""),
        signalRows(hit, maxima),
        h(
          "div",
          { class: "row" },
          h("button", { onclick: () => openMemory(hit.mem_id).catch(report) }, "Show full block"),
          h("span", { class: "mono muted" }, hit.mem_id)
        )
      )
    );
  }
}

async function executeSearch(payload, quiet) {
  const host = $("#search-results");
  if (!quiet) host.replaceChildren(h("div", { class: "panel muted" }, "Searching…"));
  const data = await api("/v1/search", { method: "POST", body: JSON.stringify(payload) });
  state.lastSearch = payload;
  state.lastSearchAt = Date.now();
  state.searchActive = true;
  renderHits(data.hits || [], data.truth_facts || [], quiet);
  return data;
}

async function runSearch(event) {
  event.preventDefault();
  const query = $("#search-query").value.trim();
  const regex = ($("#search-regex")?.value || "").trim();
  if (!query && !regex) {
    toast(t("search_empty_err"), true);
    $("#search-query")?.focus();
    return;
  }
  const kinds = $("#search-kinds")
    .value.split(",")
    .map((value) => value.trim())
    .filter(Boolean);
  const expandTerms = ($("#search-expand")?.value || "")
    .split(",")
    .map((value) => value.trim())
    .filter(Boolean);
  const globalSearch = Boolean($("#search-global")?.checked);
  const payload = {
    query,
    project: globalSearch ? "*" : $("#search-project").value.trim() || currentProject(),
    top_k: Number($("#search-top-k").value) || 10,
    include_ppr: $("#search-ppr").checked,
    exclude_session_folds: $("#search-exclude-folds").checked,
  };
  if (regex) payload.regex = regex;
  if (expandTerms.length) payload.expand_terms = expandTerms;
  if (kinds.length) payload.source_kinds = kinds;
  const prefix = $("#search-prefix").value.trim();
  if (prefix) payload.path_prefix = prefix;

  try {
    await executeSearch(payload, false);
  } catch (error) {
    $("#search-results").replaceChildren(h("div", { class: "panel empty" }, error.message));
  }
}

function clearSearchView() {
  if ($("#search-query")) $("#search-query").value = "";
  if ($("#search-regex")) $("#search-regex").value = "";
  if ($("#search-expand")) $("#search-expand").value = "";
  if ($("#search-kinds")) $("#search-kinds").value = "";
  if ($("#search-prefix")) $("#search-prefix").value = "";
  if ($("#search-global")) $("#search-global").checked = false;
  if ($("#search-project")) $("#search-project").disabled = false;
  state.searchActive = false;
  state.lastSearch = null;
  state.lastSearchAt = 0;
  $("#search-results").replaceChildren(h("div", { class: "muted" }, "Run a query to see the four-way fusion."));
}

// ── blackboard & live prompt pins ──────────────────────────────────────────

function valueText(value) {
  if (value === null || value === undefined) return "—";
  if (typeof value === "string") return value;
  try {
    return JSON.stringify(value);
  } catch {
    return String(value);
  }
}

function kpi(label, val, sub) {
  return h(
    "div",
    { class: "kpi-card" },
    h("div", { class: "kpi-label" }, label),
    h("div", { class: "kpi-val" }, String(val)),
    sub ? h("div", { class: "kpi-sub" }, String(sub)) : null
  );
}

function renderBlackboardSummary() {
  const host = $("#blackboard-summary");
  if (!host || !state.blackboard) return;
  const b = state.blackboard;
  const pinsCount = (state.facts || []).filter(
    (f) =>
      f.truth_status === "VERIFIED_TRUE" &&
      !f.invalidated_at &&
      (f.predicate === "pin" || String(f.predicate || "").startsWith("live_"))
  ).length;
  const claimedSub = t("kpi_claimed_sub")
    .replace("{{contested}}", num(b.contested || 0))
    .replace("{{consensus}}", num(b.consensus_supported || 0));
  host.replaceChildren(
    kpi(t("kpi_verified"), num(b.verified_true), t("kpi_verified_sub").replace("{{pins}}", num(pinsCount))),
    kpi(t("kpi_claimed"), num(b.claimed), claimedSub),
    kpi(t("kpi_stale"), `${num(b.stale)} / ${num(b.superseded)}`, t("kpi_stale_sub")),
    kpi(t("kpi_falsified"), num(b.falsified), t("kpi_falsified_sub")),
    kpi(
      t("kpi_agents"),
      `${num(b.distinct_agents)} / ${num(b.distinct_models)}`,
      t("kpi_agents_sub").replace("{{cross}}", num(b.cross_agent_resolutions))
    )
  );
}

async function deleteTruthFact(id, factArg) {
  const fact = factArg || (state.facts || []).find((f) => Number(f.id) === Number(id)) || null;
  const needsForce = Boolean(
    fact && !fact.invalidated_at && fact.truth_status === "VERIFIED_TRUE" && Number(fact.evidence_tier) >= 2
  );
  if (needsForce) {
    const ok = window.confirm(t("confirm_revoke_verified").replace("{{id}}", String(id)));
    if (!ok) return;
  }
  const qs = new URLSearchParams({ actor: "web-ui", reason: "ui_revoke" });
  if (needsForce) qs.set("force", "true");
  await api(`/v1/truth/${encodeURIComponent(id)}?${qs.toString()}`, { method: "DELETE" });
  delete state.sigs.truth;
  toast(t("truth_revoked_ok").replace("{{id}}", String(id)));
  await refreshTruth();
  if (state.selectedFactId === Number(id)) {
    openTruthDetail(Number(id), true).catch(() => {});
  }
}

function formatEvidenceTier(raw) {
  if (raw === null || raw === undefined || raw === "") return "";
  if (typeof raw === "number" && Number.isInteger(raw) && raw >= 0 && raw <= 3) {
    return `T${raw}`;
  }
  const s = String(raw).trim().toUpperCase();
  if (/^[0-3]$/.test(s)) return `T${s}`;
  if (/^T[0-3]$/.test(s)) return s;
  return "";
}

function prettyJsonText(val) {
  if (val === null || val === undefined) return "null";
  if (typeof val === "string") return val;
  try {
    return JSON.stringify(val, null, 2);
  } catch {
    return String(val);
  }
}

function closeTruthDetail() {
  state.selectedFactId = null;
  state.factDetail = null;
  const panel = $("#truth-detail-panel");
  if (panel) {
    panel.hidden = true;
    panel.replaceChildren();
  }
  $$("#truth-table tbody tr").forEach((tr) => tr.classList.remove("selected"));
}

async function openTruthDetail(factId, quiet) {
  const panel = $("#truth-detail-panel");
  if (!panel) return;
  state.selectedFactId = Number(factId);
  $$("#truth-table tbody tr").forEach((tr) => {
    tr.classList.toggle("selected", Number(tr.dataset.ctxId) === state.selectedFactId);
  });
  panel.hidden = false;
  if (!quiet) {
    panel.replaceChildren(h("div", { class: "muted" }, t("truth_detail_loading")));
  }
  const proj = currentProject();
  const qs = proj ? `?project=${encodeURIComponent(proj)}` : "";
  try {
    const detail = await api(`/v1/truth/${encodeURIComponent(factId)}/detail${qs}`);
    if (state.selectedFactId !== Number(factId)) return;
    if (quiet && unchanged("truth-detail:" + factId, { detail, lang: state.lang })) return;
    state.factDetail = detail;
    renderTruthDetail(detail);
    if (!quiet) {
      panel.scrollIntoView({ behavior: "smooth", block: "nearest" });
    }
  } catch (err) {
    if (quiet && err && err.status === 404) {
      closeTruthDetail();
      return;
    }
    if (!quiet) {
      panel.replaceChildren(
        h("div", { class: "truth-alert bad" }, err && err.message ? err.message : String(err))
      );
    }
  }
}

function buildFactRefutationPrompt(detail) {
  const f = detail?.fact || {};
  const proj = f.project || currentProject() || "sfoltire";
  const tier = formatEvidenceTier(f.evidence_tier) || "T0";
  const status =
    f.adjudication_state === "CONTESTED" || f.adjudication_state === "CONSENSUS_SUPPORTED"
      ? f.adjudication_state
      : f.truth_status || "CLAIMED";
  const polarity = f.polarity || "AFFIRMS";
  const scopeObj =
    f.scope_json && typeof f.scope_json === "object" && !Array.isArray(f.scope_json)
      ? f.scope_json
      : {};
  const scopeText = Object.keys(scopeObj).length ? JSON.stringify(scopeObj) : "{}";
  const deps = Array.isArray(f.depends_on_paths) && f.depends_on_paths.length
    ? f.depends_on_paths.join(", ")
    : "—";
  const lines = [
    t("truth_refute_prompt_intro"),
    "",
    `- Fact ID: #${f.id} (project="${proj}", status=${status}, tier=${tier}, polarity=${polarity})`,
    `- Subject / Predicate: ${f.subject || "—"} · ${f.predicate || "—"}`,
    `- Claim / Proposition: ${f.proposition_text || `${f.subject || ""} ${f.predicate || ""}`.trim()}`,
    `- Value JSON: ${JSON.stringify(f.value_json ?? null)}`,
    `- Scope: ${scopeText}`,
    `- Reported Evidence: ${f.evidence_ref || f.evidence_type || "none"}`,
    `- Depends on Paths: ${deps}`,
  ];
  if (f.falsifier_text) lines.push(`- Falsifier: ${f.falsifier_text}`);
  if (f.crux_cmd) lines.push(`- Crux Command: ${f.crux_cmd}`);
  lines.push(
    "",
    t("truth_refute_prompt_steps")
      .replaceAll("{{id}}", String(f.id))
      .replaceAll("{{project}}", proj)
  );
  return lines.join("\n");
}

function renderTruthDetail(detail) {
  const panel = $("#truth-detail-panel");
  if (!panel || !detail || !detail.fact) return;
  const f = detail.fact;
  const displayStatus =
    f.adjudication_state === "CONTESTED" || f.adjudication_state === "CONSENSUS_SUPPORTED"
      ? f.adjudication_state
      : f.truth_status;
  const tier = formatEvidenceTier(f.evidence_tier) || "T0";
  const tierTip = t("tier_tip_" + tier);
  const tierLabel = tierTip && tierTip.startsWith(tier) ? tierTip : `${tier} · ${tierTip}`;
  const confPct = `${Math.round(Number(f.confidence || 0) * 100)}%`;
  const authorParts = [f.author_agent || "—"];
  if (f.author_model) authorParts.push(f.author_model);
  if (f.author_family) authorParts.push(`(${f.author_family})`);

  const headerChips = h(
    "div",
    { class: "truth-meta-chips" },
    h("strong", { class: "mono" }, `${t("truth_detail_title")} #${f.id}`),
    h("span", { class: "status-chip " + displayStatus, title: displayStatus }, statusLabel(displayStatus)),
    h("span", { class: "tier-badge", title: tierTip }, tierLabel),
    badge(`${t("truth_detail_confidence")}: ${confPct}`),
    badge(authorParts.join(" · "), "user"),
    f.topic_cluster_id != null
      ? badge(`${t("truth_detail_cluster")} #${f.topic_cluster_id}${detail.topic_label ? ": " + detail.topic_label : ""}`, "assistant")
      : null
  );
  const header = h(
    "div",
    { class: "truth-detail-header" },
    headerChips,
    h(
      "div",
      { class: "row" },
      h(
        "button",
        {
          type: "button",
          class: "sm",
          title: t("truth_btn_copy_refute_tip"),
          onclick: () => copyToClipboard(buildFactRefutationPrompt(detail), t("truth_btn_copy_refute")).catch(report),
        },
        t("truth_btn_copy_refute")
      ),
      h(
        "button",
        {
          type: "button",
          class: "sm danger",
          onclick: () => deleteTruthFact(f.id, f).catch(report),
        },
        t("ctx_delete")
      ),
      h(
        "button",
        { type: "button", class: "sm", onclick: () => closeTruthDetail() },
        t("truth_detail_close")
      )
    )
  );

  const alerts = [];
  if (f.downgrade_reason) {
    alerts.push(
      h(
        "div",
        { class: "truth-alert" },
        h("b", {}, `${t("truth_detail_downgrade_label")}: `),
        f.downgrade_reason
      )
    );
  }
  if (f.revoked_by || f.revoked_reason || f.revoked_tag) {
    const revParts = [];
    if (f.revoked_tag) revParts.push(f.revoked_tag);
    if (f.revoked_by) revParts.push(`by=${f.revoked_by}`);
    if (f.revoked_reason) revParts.push(`reason=${f.revoked_reason}`);
    alerts.push(
      h(
        "div",
        { class: "truth-alert bad" },
        h("b", {}, `${t("truth_detail_revoked_label")}: `),
        revParts.join(" · ")
      )
    );
  }

  const scopeEntries =
    f.scope_json && typeof f.scope_json === "object" && !Array.isArray(f.scope_json)
      ? Object.entries(f.scope_json)
      : [];
  const deps = Array.isArray(f.depends_on_paths) ? f.depends_on_paths.filter(Boolean) : [];
  const polarity = f.polarity || "AFFIRMS";
  const postSection = h(
    "div",
    { class: "truth-section" },
    h("div", { class: "truth-section-title" }, t("truth_detail_postulated")),
    h(
      "div",
      { class: "truth-card-head" },
      h("span", { class: "polarity-badge " + polarity }, polarity),
      h("span", { class: "mono muted" }, `${f.subject} · ${f.predicate}`),
      f.evidence_ref ? h("span", { class: "mono muted" }, `ref=${f.evidence_ref}`) : null
    ),
    h("div", { class: "truth-prop-text" }, f.proposition_text || `${f.subject} ${f.predicate}`),
    scopeEntries.length
      ? h(
          "div",
          { class: "truth-kv-row" },
          h("span", { class: "truth-kv-label" }, `${t("truth_detail_scope")}:`),
          ...scopeEntries.map(([k, v]) => h("span", { class: "truth-scope-chip" }, `${k}=${String(v)}`))
        )
      : null,
    f.falsifier_text
      ? h(
          "div",
          { class: "truth-kv-row" },
          h("span", { class: "truth-kv-label" }, `${t("truth_detail_falsifier")}:`),
          h("span", {}, f.falsifier_text)
        )
      : null,
    f.crux_cmd
      ? h(
          "div",
          { class: "truth-kv-row" },
          h("span", { class: "truth-kv-label" }, `${t("truth_detail_crux")}:`),
          h("span", { class: "mono" }, f.crux_cmd)
        )
      : null,
    deps.length
      ? h(
          "div",
          { class: "truth-kv-row" },
          h("span", { class: "truth-kv-label" }, `${t("truth_detail_deps")}:`),
          ...deps.map((p) => h("span", { class: "truth-scope-chip" }, p))
        )
      : null,
    h("div", { class: "truth-kv-label mt-8" }, `${t("truth_detail_empty_value")}:`),
    h("pre", { class: "truth-excerpt" }, prettyJsonText(f.value_json))
  );

  const witnesses = Array.isArray(detail.witnesses) ? detail.witnesses : [];
  const witNodes = witnesses.length
    ? witnesses.map((w) => {
        const span =
          w.span_start_line != null && w.span_end_line != null
            ? `L${w.span_start_line}-L${w.span_end_line}`
            : "";
        const loc = [w.file_path || "", span].filter(Boolean).join(":");
        const by = [w.asserted_by_agent, w.asserted_by_family].filter(Boolean).join(" / ");
        return h(
          "div",
          { class: "truth-witness-card" },
          h(
            "div",
            { class: "truth-card-head" },
            badge(w.witness_kind, "assistant"),
            w.verified_by_rust ? badge(t("truth_detail_verified_rust"), "assistant") : null,
            badge(`T${w.granted_tier}`),
            loc ? h("span", { class: "mono" }, loc) : null,
            w.memory_block_id
              ? h(
                  "button",
                  {
                    type: "button",
                    class: "sm",
                    onclick: () => openMemory(w.memory_block_id).catch(report),
                  },
                  `${t("truth_detail_open_mem")} ${w.memory_block_id}`
                )
              : null,
            w.source_event_id != null ? badge(`event:${w.source_event_id}`) : null,
            h("span", { class: "muted" }, fmtTime(w.verified_at))
          ),
          w.content_sha256
            ? h("div", { class: "truth-kv-row mono muted" }, `sha256=${w.content_sha256}`)
            : null,
          w.entailment_claim
            ? h(
                "div",
                { class: "truth-kv-row" },
                h("span", { class: "truth-kv-label" }, `${t("truth_detail_entailment")}${by ? " (" + by + ")" : ""}:`),
                h("span", {}, w.entailment_claim)
              )
            : by
              ? h("div", { class: "truth-kv-row muted" }, `asserted_by=${by}`)
              : null,
          w.verified_excerpt ? h("pre", { class: "truth-excerpt" }, w.verified_excerpt) : null
        );
      })
    : [h("div", { class: "hint-box" }, t("truth_detail_no_witnesses"))];

  const witSection = h(
    "div",
    { class: "truth-section" },
    h("div", { class: "truth-section-title" }, `${t("truth_detail_witnesses")} (${witnesses.length})`),
    ...witNodes
  );

  const edges = Array.isArray(detail.edges) ? detail.edges : [];
  const adjs = Array.isArray(detail.adjudications) ? detail.adjudications : [];
  const graphChildren = [];
  if (!edges.length && !adjs.length) {
    graphChildren.push(h("div", { class: "muted" }, t("truth_detail_no_edges")));
  } else {
    if (edges.length) {
      graphChildren.push(h("div", { class: "truth-kv-label" }, `${t("truth_detail_edges")} (${edges.length}):`));
      for (const e of edges) {
        const peerMeta = [e.peer_agent, e.peer_model, e.peer_family].filter(Boolean).join(" / ");
        const arrow = e.direction === "outgoing" ? "→" : "←";
        graphChildren.push(
          h(
            "div",
            { class: "truth-edge-card" + (e.invalidated_at ? " truth-revoked-row" : "") },
            h(
              "div",
              { class: "truth-card-head" },
              badge(`${arrow} ${e.edge_kind}`, e.edge_kind === "ATTACKS" ? "tool" : e.edge_kind === "QUALIFIES_SCOPE" ? "user" : "assistant"),
              badge(e.detector_kind),
              h("span", { class: "status-chip " + e.peer_state }, statusLabel(e.peer_state)),
              badge(`T${e.peer_tier}`),
              e.scope_compatible === false ? badge("disjoint-scope") : null,
              e.invalidated_at ? badge(t("truth_detail_revoked_badge"), "pruned") : null,
              h(
                "button",
                {
                  type: "button",
                  class: "link-btn",
                  onclick: () => openTruthDetail(e.peer_fact_id).catch(report),
                },
                `${t("truth_detail_inspect_peer")} #${e.peer_fact_id}`
              ),
              peerMeta ? h("span", { class: "muted mono" }, peerMeta) : null
            ),
            h("div", { class: "mono muted" }, e.peer_subject),
            h("div", {}, e.peer_proposition)
          )
        );
      }
    }
    if (adjs.length) {
      graphChildren.push(h("div", { class: "truth-kv-label mt-8" }, `${t("truth_detail_adjudications")} (${adjs.length}):`));
      for (const a of adjs) {
        const verdictBadge =
          a.swap_consistent === true
            ? badge(t("truth_detail_swap_ok"), "assistant")
            : a.swap_consistent === false
              ? badge(t("truth_detail_swap_fail"), "tool")
              : badge(t("truth_detail_pending"));
        graphChildren.push(
          h(
            "div",
            { class: "truth-adj-card" },
            h(
              "div",
              { class: "truth-card-head" },
              h("span", { class: "mono" }, a.dossier_token),
              verdictBadge,
              a.judge_model ? badge(`${a.judge_model}${a.judge_family ? " (" + a.judge_family + ")" : ""}`, "user") : null,
              h("span", { class: "muted" }, fmtTime(a.resolved_at || a.created_at))
            ),
            h(
              "div",
              { class: "truth-kv-row mono muted" },
              `candidates=[${(a.candidate_fact_ids || []).join(", ")}] · pass1=${a.pass1_winner_fact_id ?? "—"} · pass2=${a.pass2_winner_fact_id ?? "—"}`
            ),
            a.proposed_crux_cmd
              ? h("div", { class: "truth-kv-row mono" }, `crux: ${a.proposed_crux_cmd}`)
              : null
          )
        );
      }
    }
  }
  const graphSection = h(
    "div",
    { class: "truth-section" },
    h("div", { class: "truth-section-title" }, t("truth_detail_graph")),
    ...graphChildren
  );

  panel.hidden = false;
  panel.replaceChildren(header, ...alerts, postSection, witSection, graphSection);
}

function renderTruth() {
  const host = $("#truth-table");
  renderBlackboardSummary();
  if (unchanged("truth", { facts: state.facts, selectedFactId: state.selectedFactId, lang: state.lang })) return;
  if (!state.facts.length) {
    host.replaceChildren(h("div", { class: "empty" }, t("no_facts")));
    return;
  }
  const rows = state.facts.map((fact) => {
    const isPin =
      fact.truth_status === "VERIFIED_TRUE" &&
      (fact.predicate === "pin" || String(fact.predicate || "").startsWith("live_"));
    const predCell = h(
      "td",
      { class: "mono" },
      fact.predicate,
      isPin ? h("span", { class: "saved-pct", title: "Injected at prompt tail (0% KV invalidation)" }, " 📌") : null
    );
    const displayStatus =
      fact.adjudication_state === "CONTESTED" || fact.adjudication_state === "CONSENSUS_SUPPORTED"
        ? fact.adjudication_state
        : fact.truth_status;
    const tier = formatEvidenceTier(fact.evidence_tier);
    const tierTip = tier ? t("tier_tip_" + tier) : "";
    const valStr = valueText(fact.value_json);
    const evStr = fact.evidence_ref || fact.evidence_type || "—";
    const rowCls = [
      "clickable",
      state.selectedFactId === fact.id ? "selected" : "",
      fact.invalidated_at ? "truth-revoked-row" : "",
    ]
      .filter(Boolean)
      .join(" ");
    const row = h(
      "tr",
      {
        class: rowCls,
        title: fact.downgrade_reason
          ? `${t("truth_detail_downgrade_label")}: ${fact.downgrade_reason}`
          : fact.evidence_ref
            ? `Evidence: ${fact.evidence_ref}`
            : "",
        "data-ctx-kind": "fact",
        "data-ctx-id": String(fact.id),
        "data-ctx-label": fact.subject,
      },
      h(
        "td",
        {},
        h(
          "span",
          { class: "status-chip " + displayStatus, title: displayStatus },
          statusLabel(displayStatus)
        ),
        tier ? h("span", { class: "tier-badge", title: tierTip }, tier) : null
      ),
      h("td", { class: "mono cell-ellipsis", title: fact.subject || "" }, fact.subject || "—"),
      predCell,
      h("td", { class: "mono cell-ellipsis", title: valStr }, valStr),
      cell(fact.author_agent || "—", "mono"),
      h("td", { class: "mono cell-ellipsis", title: evStr }, evStr),
      cell(fmtTime(fact.created_at)),
      h(
        "td",
        {},
        h(
          "button",
          {
            type: "button",
            class: "sm danger",
            title: t("ctx_delete"),
            onclick: (ev) => {
              ev.stopPropagation();
              deleteTruthFact(fact.id, fact).catch(report);
            },
          },
          "×"
        )
      )
    );
    row.addEventListener("click", (ev) => {
      if (ev.target.closest("button")) return;
      openTruthDetail(fact.id).catch(report);
    });
    return row;
  });
  host.replaceChildren(
    table(["status", "subject", "predicate", "value", "agent", "evidence", "created", ""], rows, t("no_facts"), null, "truth")
  );
}

async function refreshTruth() {
  const project = currentProject();
  const params = new URLSearchParams({ limit: $("#truth-limit").value || "100" });
  if (project) params.set("project", project);
  const subject = $("#truth-subject").value.trim();
  if (subject) params.set("subject", subject);
  const status = $("#truth-status").value;
  if (status) params.set("status", status);
  if ($("#truth-include-revoked")?.checked) params.set("include_revoked", "true");
  const bbParams = new URLSearchParams();
  if (project) bbParams.set("project", project);

  const [data, bb] = await Promise.all([
    api("/v1/truth?" + params.toString()),
    api("/v1/blackboard?" + bbParams.toString()).catch(() => null),
  ]);
  state.facts = data.facts || [];
  state.blackboard = bb;
  renderTruth();
  if (state.selectedFactId != null) {
    openTruthDetail(state.selectedFactId, true).catch(() => {});
  }
}

async function submitFact(event) {
  event.preventDefault();
  const rawVal = $("#report-value").value.trim();
  let value;
  try {
    value = JSON.parse(rawVal);
  } catch {
    // Allow plain text convenience so users injecting quick pins don't have to wrap quotes.
    value = rawVal;
  }
  const paths = $("#report-paths")
    .value.split(",")
    .map((entry) => entry.trim())
    .filter(Boolean);
  const payload = {
    project: currentProject(),
    subject: $("#report-subject").value.trim(),
    predicate: $("#report-predicate").value.trim(),
    value,
    truth_status: $("#report-status").value,
    author_agent: $("#report-agent").value.trim() || "web-ui",
    depends_on_paths: paths,
    evidence_type: "manual",
    evidence_ref: $("#report-evidence-ref").value.trim(),
  };
  try {
    const fact = await api("/v1/truth", { method: "POST", body: JSON.stringify(payload) });
    toast(`Fact #${fact.id} stored as ${fact.truth_status}`);
    await refreshTruth();
  } catch (error) {
    report(error);
  }
}

// ── knowledge bases + side-by-side comparator ──────────────────────────────

function selectProject(project) {
  state.project = project;
  state.selectedSession = "";
  state.sessionsLimit = 0;
  state.messages = [];
  closeTruthDetail();
  state.sigs = {};
  localStorage.setItem("sfoltire.project", state.project);
  renderProjectSelect();
  $("#search-project").value = state.project;
  renderMessages();
  renderKnowledgeBases();
  Promise.allSettled([refreshSessions(), refreshBlocks(), refreshTruth()]);
}

async function triggerReembed(project) {
  const res = await api(`/v1/projects/${encodeURIComponent(project)}/reembed`, {
    method: "POST",
    body: JSON.stringify({ upgrade_legacy: true }),
  });
  toast(`Queued 1024d embedding job #${res.job_id} for "${project}".`);
  await refreshStatus();
  if ($("#tab-system").classList.contains("active")) {
    await refreshSystem();
  }
}

async function triggerDocGraph(project) {
  const res = await api(`/v1/projects/${encodeURIComponent(project)}/graph`, { method: "POST" });
  toast(`Built ${num(res.doc_edges)} document/chat graph edges for "${project}".`);
  await refreshKnowledgeBases();
  if ($("#tab-graph")?.classList.contains("active") && ($("#graph-kb-select")?.value || currentProject()) === project) {
    await refreshGraph();
  }
}

async function activateProxyProject(project) {
  await api("/v1/settings", {
    method: "POST",
    body: JSON.stringify({ project }),
  });
  state.project = project;
  const select = $("#project-select");
  if (select && select.value !== project) select.value = project;
  toast(`Proxy & MCP default KB activated: ${project}`);
  await Promise.all([refreshStatus(), refreshKnowledgeBases(), refreshVisible()]);
}

function renderKnowledgeBases() {
  const host = $("#kbs-table");
  if (!host) return;
  const active = currentProject();
  const gatewayDefault = state.health?.project || "";
  if (!state.projects.length) {
    host.replaceChildren(h("div", { class: "empty" }, "No Knowledge Bases found."));
    return;
  }
  const rows = state.projects.map((kb) => {
    const isCurrent = kb.project === active;
    const isGatewayDefault = kb.project === gatewayDefault;
    const titleCell = h(
      "td",
      {},
      h(
        "div",
        { class: "kb-title row" },
        h("span", {}, kb.title || kb.project),
        isGatewayDefault
          ? badge("Proxy/MCP ★", "assistant", "Default KB active in :8083 proxy and MCP")
          : null
      ),
      kb.description ? h("div", { class: "kb-desc" }, kb.description) : null,
      kb.root_path ? h("div", { class: "kb-desc mono" }, kb.root_path) : null
    );
    const actionsCell = h(
      "td",
      {},
      h(
        "div",
        { class: "row" },
        h(
          "button",
          {
            type: "button",
            class: isCurrent ? "sm primary" : "sm",
            onclick: () => {
              selectProject(kb.project);
              toast(`Viewing KB: ${kb.project}`);
            },
          },
          isCurrent ? "Viewing" : "View"
        ),
        h(
          "button",
          {
            type: "button",
            class: isGatewayDefault ? "sm ok" : "sm primary",
            disabled: isGatewayDefault,
            title: isGatewayDefault
              ? "This KB is already the active default for :8083 proxy and MCP"
              : "Switch the live :8083 proxy & MCP default KB to this Knowledge Base",
            onclick: () => activateProxyProject(kb.project).catch(report),
          },
          isGatewayDefault ? "Proxy Active" : "Activate Proxy/MCP"
        ),
        kb.root_path
          ? h(
              "button",
              { type: "button", class: "sm", onclick: () => reindexKb(kb).catch(report) },
              "Re-index"
            )
          : null,
        h(
          "button",
          {
            type: "button",
            class: "sm",
            title: "Open 4th-leg PPR Graph Explorer for this Knowledge Base",
            onclick: () => openGraphFor(kb.project),
          },
          "Graph"
        ),
        h(
          "button",
          {
            type: "button",
            class: "sm",
            title: "Build/refresh sequential & cross-reference PPR graph edges for this Knowledge Base",
            onclick: () => triggerDocGraph(kb.project).catch(report),
          },
          "Build Graph"
        ),
        h(
          "button",
          {
            type: "button",
            class: "sm",
            title: "Run background 1024d embedding / upgrade job for this KB",
            onclick: () => triggerReembed(kb.project).catch(report),
          },
          "1024d"
        ),
        h(
          "button",
          {
            type: "button",
            class: "sm danger",
            onclick: () => deleteKb(kb.project).catch(report),
          },
          "×"
        )
      )
    );
    return h(
      "tr",
      {
        class: isCurrent ? "selected" : "",
        "data-ctx-kind": "kb",
        "data-ctx-id": kb.project,
        "data-ctx-label": kb.title || kb.project,
      },
      cell(kb.project, "mono"),
      titleCell,
      cell(kb.source_kind || "mixed", "mono"),
      cell(num(kb.sessions || 0), "num"),
      cell(num(kb.blocks), "num"),
      cell(num(kb.embeddings), "num"),
      cell(num(kb.edges), "num"),
      cell(num(kb.truth_facts), "num"),
      actionsCell
    );
  });
  host.replaceChildren(
    table(
      ["project", "title & root", "kind", "sess", "blocks", "emb", "edges", "truth", "actions"],
      rows,
      "No Knowledge Bases.",
      null,
      "kbs"
    )
  );
}

async function refreshKnowledgeBases() {
  await loadProjects();
  state.projectsAt = Date.now();
  renderProjectSelect();
  renderKnowledgeBases();
}

async function reindexKb(kb) {
  const reportData = await api("/v1/index", {
    method: "POST",
    body: JSON.stringify({ root: kb.root_path, project: kb.project, embed: true, prune: false }),
  });
  toast(`Re-indexed ${kb.project}: ${num(reportData.blocks)} blocks, ${num(reportData.edges)} edges.`);
  await refreshKnowledgeBases();
}

async function deleteKb(project) {
  const ok = window.confirm(
    `Delete Knowledge Base "${project}"?\n\nRemoves all sessions, messages, memory blocks, edges, and truth facts belonging to "${project}".`
  );
  if (!ok) return;
  await api(`/v1/projects/${encodeURIComponent(project)}`, { method: "DELETE" });
  toast(`Deleted Knowledge Base "${project}".`);
  if (state.project === project) state.project = "";
  await refreshKnowledgeBases();
  await refreshStatus();
  if (currentProject()) selectProject(currentProject());
}

async function resetEntireDb() {
  const typed = window.prompt(
    "TRUNCATE all KB tables (sessions, messages, memory_blocks, code_edges, indexed_files, truth_facts, projects) back to zero?\n\nType RESET_ALL to confirm:"
  );
  if (typed !== "RESET_ALL") {
    if (typed !== null) toast("Reset cancelled.", true);
    return;
  }
  await api("/v1/db/reset", { method: "POST", body: JSON.stringify({ confirm: "RESET_ALL" }) });
  state.projects = [];
  state.sessions = [];
  state.messages = [];
  state.blocks = [];
  state.facts = [];
  closeTruthDetail();
  state.selectedSession = "";
  state.sigs = {};
  toast("Database reset cleanly to zero.");
  await refreshStatus();
  await refreshKnowledgeBases();
  renderSessions();
  renderMessages();
  renderBlocks();
  renderTruth();
}

function parsePastedDocuments(rawText, defaultTitle) {
  const text = (rawText || "").trim();
  if (!text) return [];
  const marker = /^---\s*doc:\s*(.+?)\s*---\s*$/gm;
  const matches = Array.from(text.matchAll(marker));
  if (!matches.length) {
    return [{ title: (defaultTitle || "").trim() || "notes.md", content: text }];
  }
  const docs = [];
  if (matches[0].index > 0) {
    const head = text.slice(0, matches[0].index).trim();
    if (head) docs.push({ title: (defaultTitle || "").trim() || "notes.md", content: head });
  }
  for (let i = 0; i < matches.length; i++) {
    const start = matches[i].index + matches[i][0].length;
    const end = i + 1 < matches.length ? matches[i + 1].index : text.length;
    const content = text.slice(start, end).trim();
    const title = matches[i][1].trim() || `doc-${i + 1}.md`;
    if (content) docs.push({ title, content });
  }
  return docs;
}

async function submitKbForm(event) {
  event.preventDefault();
  const project = $("#kb-project").value.trim();
  if (!project) return;
  const docs = parsePastedDocuments($("#kb-doc-content").value, $("#kb-doc-title").value);
  const activate = Boolean($("#kb-activate-now")?.checked);
  const payload = {
    project,
    title: $("#kb-title").value.trim() || project,
    description: $("#kb-description").value.trim(),
    source_kind: $("#kb-kind").value,
    root_path: $("#kb-root").value.trim(),
    index_root: $("#kb-index-root").checked,
    activate,
    documents: docs,
    embed: true,
  };
  try {
    const result = await api("/v1/projects", { method: "POST", body: JSON.stringify(payload) });
    const indexedBlocks = result.indexed ? result.indexed.blocks : 0;
    const jobNote = result.async_job_id ? ` · background 1024d job #${result.async_job_id}` : "";
    toast(
      `Saved KB "${project}" (${num(result.ingested_blocks || 0)} doc blocks, ${num(indexedBlocks)} code blocks, ${num(result.doc_edges || 0)} doc edges${jobNote}).`
    );
    $("#kb-doc-title").value = "";
    $("#kb-doc-content").value = "";
    await refreshKnowledgeBases();
    if (activate) await refreshStatus();
    selectProject(project);
  } catch (error) {
    report(error);
  }
}

// ── side-by-side KB & session pruned comparator ────────────────────────────

function syncCompareProjectOptions() {
  const selA = $("#cmp-kb-a");
  const selB = $("#cmp-kb-b");
  if (!selA || !selB || !state.projects.length) return;
  const prevA = selA.value;
  const prevB = selB.value;

  const makeOpts = () =>
    state.projects.map((p) => h("option", { value: p.project }, `${p.project} (${num(p.blocks)} blk · ${num(p.sessions || 0)} sess)`));

  selA.replaceChildren(...makeOpts());
  selB.replaceChildren(...makeOpts());

  const names = projectNames();
  if (prevA && names.includes(prevA)) selA.value = prevA;
  else {
    const benchHi = names.find((n) => n.includes("high") && !n.includes("xhigh"));
    selA.value = benchHi || names[0];
  }
  if (prevB && names.includes(prevB)) selB.value = prevB;
  else {
    const benchXhi = names.find((n) => n.includes("xhigh"));
    selB.value = benchXhi || names[Math.min(1, names.length - 1)];
  }
  loadCompareSessions("a").catch(() => {});
  loadCompareSessions("b").catch(() => {});
}

async function loadCompareSessions(side) {
  const kbSel = side === "a" ? $("#cmp-kb-a") : $("#cmp-kb-b");
  const sessSel = side === "a" ? $("#cmp-sess-a") : $("#cmp-sess-b");
  if (!kbSel || !sessSel || !kbSel.value) return;
  const prev = sessSel.value;
  const data = await api(`/v1/sessions?project=${encodeURIComponent(kbSel.value)}&limit=30`);
  const list = data.sessions || [];
  if (side === "a") state.cmpSessionsA = list;
  else state.cmpSessionsB = list;

  const opts = [h("option", { value: "" }, `(All ${list.length} sessions)`)];
  for (const s of list) {
    opts.push(
      h(
        "option",
        { value: s.id },
        `${String(s.id).slice(0, 8)} · ${s.model} · ${num(s.message_count)}m · ${num(s.folded_count)} fold (${pct(s.saved_pct)})`
      )
    );
  }
  sessSel.replaceChildren(...opts);
  if (prev && list.some((s) => s.id === prev)) sessSel.value = prev;
}

async function collectFoldedForComparison(project, sessionId, sessionsList) {
  const targets = sessionId
    ? sessionsList.filter((s) => s.id === sessionId)
    : sessionsList.slice(0, 5);
  const byMem = new Map();
  for (const s of targets) {
    const data = await api(`/v1/sessions/${encodeURIComponent(s.id)}/messages?limit=500`);
    for (const m of data.messages || []) {
      if (!Array.isArray(m.folded_blocks)) continue;
      for (const f of m.folded_blocks) {
        if (!f || !f.mem_id) continue;
        const prev = byMem.get(f.mem_id);
        if (!prev || Number(f.saved_chars || 0) > Number(prev.saved_chars || 0)) {
          byMem.set(f.mem_id, Object.assign({}, f, { session_id: s.id }));
        }
      }
    }
  }
  return { targets, foldedMap: byMem };
}

function summarizeSide(kbMeta, sessions) {
  const msgs = sessions.reduce((a, s) => a + Number(s.message_count || 0), 0);
  const prompt = sessions.reduce((a, s) => a + Number(s.total_prompt_tokens || 0), 0);
  const cached = sessions.reduce((a, s) => a + Number(s.total_cached_tokens || 0), 0);
  const kv = prompt > 0 ? (100 * cached) / prompt : 0;
  const folded = sessions.reduce((a, s) => a + Number(s.folded_count || 0), 0);
  const savedChars = sessions.reduce((a, s) => a + Number(s.saved_chars || 0), 0);
  const origChars = sessions.reduce((a, s) => a + Number(s.original_chars || 0), 0);
  const cumChars = sessions.reduce((a, s) => a + Number(s.cumulative_saved_chars || 0), 0);
  const effPct = computeEffectiveSavedPct(prompt, cumChars, savedChars, origChars);
  const withTokS = sessions.filter((s) => s.avg_tok_s != null);
  const avgTokS = withTokS.length
    ? withTokS.reduce((a, s) => a + Number(s.avg_tok_s), 0) / withTokS.length
    : null;
  const withTtft = sessions.filter((s) => s.avg_ttft_ms != null);
  const avgTtft = withTtft.length
    ? withTtft.reduce((a, s) => a + Number(s.avg_ttft_ms), 0) / withTtft.length
    : null;
  return {
    kb: kbMeta || {},
    sessionCount: sessions.length,
    msgs,
    prompt,
    cached,
    kv,
    folded,
    savedTok: savedTokensFromChars(savedChars),
    effPct,
    avgTokS,
    avgTtft,
  };
}

async function runCompare() {
  const kbA = $("#cmp-kb-a").value;
  const kbB = $("#cmp-kb-b").value;
  const sessA = $("#cmp-sess-a").value;
  const sessB = $("#cmp-sess-b").value;
  const host = $("#compare-output");
  if (!kbA || !kbB) return;

  host.replaceChildren(h("div", { class: "muted" }, "Comparing…"));
  try {
    const [resA, resB] = await Promise.all([
      collectFoldedForComparison(kbA, sessA, state.cmpSessionsA),
      collectFoldedForComparison(kbB, sessB, state.cmpSessionsB),
    ]);
    const metaA = state.projects.find((p) => p.project === kbA);
    const metaB = state.projects.find((p) => p.project === kbB);
    const sumA = summarizeSide(metaA, sessA ? resA.targets : state.cmpSessionsA);
    const sumB = summarizeSide(metaB, sessB ? resB.targets : state.cmpSessionsB);

    const labelA = sessA ? `${kbA} (${sessA.slice(0, 8)})` : `${kbA} (KB total)`;
    const labelB = sessB ? `${kbB} (${sessB.slice(0, 8)})` : `${kbB} (KB total)`;

    const metricRows = [
      ["Source Kind", sumA.kb.source_kind || "mixed", sumB.kb.source_kind || "mixed"],
      ["KB Blocks / 1024d Embeddings", `${num(sumA.kb.blocks || 0)} / ${num(sumA.kb.embeddings || 0)}`, `${num(sumB.kb.blocks || 0)} / ${num(sumB.kb.embeddings || 0)}`],
      ["Graph Edges (PPR 4th Leg)", num(sumA.kb.edges || 0), num(sumB.kb.edges || 0)],
      ["Truth Facts (Blackboard)", num(sumA.kb.truth_facts || 0), num(sumB.kb.truth_facts || 0)],
      ["Sessions / Messages", `${num(sumA.sessionCount)} / ${num(sumA.msgs)}`, `${num(sumB.sessionCount)} / ${num(sumB.msgs)}`],
      ["Prompt Tokens Σ", num(sumA.prompt), num(sumB.prompt)],
      ["KV Cache Hit %", pct(sumA.kv), pct(sumB.kv)],
      ["Unique Folded Blocks", num(sumA.folded), num(sumB.folded)],
      ["Saved Tokens (%)", `~${compactTok(sumA.savedTok)} (${pct(sumA.effPct)})`, `~${compactTok(sumB.savedTok)} (${pct(sumB.effPct)})`],
      [
        "Avg tok/s · Avg TTFT",
        `${sumA.avgTokS == null ? "—" : sumA.avgTokS.toFixed(1) + " tok/s"} · ${sumA.avgTtft == null ? "—" : sumA.avgTtft.toFixed(0) + " ms"}`,
        `${sumB.avgTokS == null ? "—" : sumB.avgTokS.toFixed(1) + " tok/s"} · ${sumB.avgTtft == null ? "—" : sumB.avgTtft.toFixed(0) + " ms"}`,
      ],
    ].map(([metric, va, vb]) => h("tr", {}, h("td", {}, h("b", {}, metric)), cell(va, "num mono"), cell(vb, "num mono")));

    const renderFoldSide = (sideLabel, ownMap, otherMap) => {
      const items = Array.from(ownMap.values()).sort((x, y) => Number(y.saved_chars || 0) - Number(x.saved_chars || 0));
      const rows = items.map((f) => {
        const shared = otherMap.has(f.mem_id);
        const orig = Number(f.original_chars || 0);
        const saved = Number(f.saved_chars || 0);
        const p = orig > 0 ? ((100 * saved) / orig).toFixed(1) + "%" : "—";
        return h(
          "tr",
          { class: shared ? "" : "diff-only" },
          h(
            "td",
            { class: "mono" },
            h(
              "button",
              { class: "sm mono", onclick: () => openMemory(f.mem_id).catch(report) },
              f.mem_id.slice(0, 12) + "…"
            )
          ),
          cell(f.kind || "—", "mono"),
          cell(short(f.path || f.reason || "—", 36), "mono"),
          cell(`~${compactTok(savedTokensFromChars(saved))} (${p})`, "num"),
          h("td", {}, badge(shared ? "shared" : "unique", shared ? "" : "user"))
        );
      });
      return h(
        "div",
        {},
        h("h3", { class: "sub" }, `${sideLabel} — Pruned Blocks (${items.length})`),
        h("div", { class: "table-wrap" }, table(["mem_id", "kind", "path / reason", "saved (%)", "diff"], rows, "0 pruned blocks in this selection."))
      );
    };

    host.replaceChildren(
      h("div", { class: "table-wrap" }, table(["Metric", labelA, labelB], metricRows, "", null, "cmp-metrics")),
      h(
        "div",
        { class: "diff-grid" },
        renderFoldSide(labelA, resA.foldedMap, resB.foldedMap),
        renderFoldSide(labelB, resB.foldedMap, resA.foldedMap)
      )
    );
  } catch (error) {
    host.replaceChildren(h("div", { class: "empty" }, error.message));
  }
}

function clearCompareView() {
  const host = $("#compare-output");
  if (host) host.replaceChildren();
}

// ── 4th-leg PPR graph explorer ─────────────────────────────────────────────

function syncGraphProjectOptions() {
  const sel = $("#graph-kb-select");
  if (!sel) return;
  const list = state.projects.length ? state.projects : [{ project: currentProject(), title: currentProject(), edges: 0 }];
  const prev = sel.value;
  sel.replaceChildren(
    ...list.map((p) =>
      h("option", { value: p.project }, `${p.project} (${num(p.edges || 0)} edges · ${num(p.blocks || 0)} blk)`)
    )
  );
  const names = projectNames();
  if (prev && names.includes(prev)) sel.value = prev;
  else if (currentProject()) sel.value = currentProject();
}

function openGraphFor(project) {
  syncGraphProjectOptions();
  const sel = $("#graph-kb-select");
  if (sel && project) sel.value = project;
  activateTab("graph");
}

async function refreshGraph() {
  syncGraphProjectOptions();
  const proj = $("#graph-kb-select")?.value || currentProject();
  if (!proj) return;
  const data = await api(`/v1/projects/${encodeURIComponent(proj)}/graph`);
  const summaryHost = $("#graph-summary");
  if (summaryHost) {
    const kindKpis = (data.by_kind || []).slice(0, 4).map((k) =>
      kpi(k.edge_kind, num(k.count), `Project "${data.project}"`)
    );
    summaryHost.replaceChildren(
      kpi("Total Edges", num(data.total_edges || 0), `4th-leg PPR graph · ${data.project}`),
      kpi("Hubs", num((data.top_nodes || []).length), "Highest in/out degree nodes"),
      ...kindKpis
    );
  }
  const hubsHost = $("#graph-hubs-table");
  if (hubsHost) {
    const hubRows = (data.top_nodes || []).map((n) =>
      h(
        "tr",
        {
          "data-ctx-kind": "block",
          "data-ctx-id": n.mem_id,
          "data-ctx-label": n.path || n.mem_id,
        },
        h(
          "td",
          {},
          h(
            "button",
            { type: "button", class: "mem-link", onclick: () => inspectGraphNode(proj, n.mem_id).catch(report) },
            n.mem_id
          )
        ),
        h("td", {}, badge(n.source_kind, n.source_kind)),
        h("td", { class: "mono cell-ellipsis", title: n.path || "" }, n.path || "—"),
        h("td", { class: "mono cell-ellipsis", title: n.symbol || "" }, n.symbol || "—"),
        cell(num(n.degree || 0), "num")
      )
    );
    hubsHost.replaceChildren(
      table(["mem_id", "kind", "path", "symbol", "degree"], hubRows, "0 graph hub nodes in this KB yet. Click 'Build Doc/Session Graph' or 'Re-index AST + Graph'.", null, "graph-hubs")
    );
  }
  const edgesHost = $("#graph-edges-table");
  if (edgesHost) {
    const edgeRows = (data.sample_edges || []).map((e) =>
      h(
        "tr",
        {},
        h(
          "td",
          {},
          h(
            "button",
            { type: "button", class: "mem-link", onclick: () => inspectGraphNode(proj, e.src_mem_id).catch(report) },
            short(e.src_label || e.src_mem_id, 40)
          )
        ),
        cell(e.edge_kind, "mono"),
        h(
          "td",
          {},
          h(
            "button",
            { type: "button", class: "mem-link", onclick: () => inspectGraphNode(proj, e.dst_mem_id).catch(report) },
            short(e.dst_label || e.dst_mem_id, 40)
          )
        ),
        cell(Number(e.weight || 0).toFixed(2), "num")
      )
    );
    edgesHost.replaceChildren(
      table(["source", "edge_kind", "target", "weight"], edgeRows, "0 graph edges in this KB yet.", null, "graph-edges")
    );
  }
}

async function inspectGraphNode(project, memId) {
  const host = $("#graph-inspector");
  if (!host) {
    return openMemory(memId);
  }
  host.hidden = false;
  host.replaceChildren(h("div", { class: "muted" }, `Inspecting ${memId}…`));
  const [nbData, symData] = await Promise.all([
    api("/v1/inspect", {
      method: "POST",
      body: JSON.stringify({ action: "neighbors", project, target: memId, depth: 2, direction: "both", top_k: 20 }),
    }),
    api("/v1/inspect", {
      method: "POST",
      body: JSON.stringify({ action: "symbol", project, target: memId, max_chars: 4000 }),
    }).catch(() => null),
  ]);
  const target = nbData.target || symData?.target || { mem_id: memId };
  const label = target.symbol ? `${target.path || ""}:${target.line_start || 0} · ${target.symbol}` : (target.path || memId);
  const head = h(
    "div",
    { class: "panel-head" },
    h("h3", { class: "sub mono" }, `Inspector · ${label}`),
    h(
      "div",
      { class: "row" },
      h("button", { type: "button", class: "sm", onclick: () => openMemory(memId).catch(report) }, "Raw Block"),
      h("button", { type: "button", class: "sm", onclick: () => { host.hidden = true; } }, "Close")
    )
  );
  const nbRows = (nbData.neighbors || []).map((n) =>
    h(
      "tr",
      {},
      cell(`${n.hop}`, "num"),
      cell(n.direction, "mono"),
      cell(n.edge_kind, "mono"),
      h(
        "td",
        {},
        h(
          "button",
          { type: "button", class: "mem-link", onclick: () => inspectGraphNode(project, n.mem_id).catch(report) },
          short(n.symbol || n.path || n.mem_id, 44)
        )
      ),
      cell(n.path ? `${n.path}:${n.line_start}` : "—", "mono"),
      cell(Number(n.weight || 0).toFixed(2), "num")
    )
  );
  const impList = (nbData.imports || []).map((imp) =>
    h(
      "button",
      { type: "button", class: "sm mono", onclick: () => inspectGraphNode(project, imp.mem_id).catch(report) },
      `${imp.direction === "out" ? "→" : "←"} ${imp.path || imp.mem_id}`
    )
  );
  const parts = [head];
  if (impList.length) {
    parts.push(h("div", { class: "row mt-8" }, h("span", { class: "muted" }, "Imports:"), ...impList));
  }
  parts.push(
    h("div", { class: "table-wrap mt-8" }, table(["hop", "dir", "kind", "neighbor", "location", "weight"], nbRows, "0 call/inherit neighbors for this node."))
  );
  if (symData && symData.code) {
    parts.push(
      h("pre", { class: "content mt-8" }, symData.code + (symData.truncated ? "\n… [truncated]" : ""))
    );
  }
  host.replaceChildren(...parts);
}

async function rebuildAstGraphForSelection() {
  const proj = $("#graph-kb-select")?.value || currentProject();
  const kb = state.projects.find((p) => p.project === proj);
  if (!kb || !kb.root_path) {
    toast(`KB "${proj}" has no root_path configured for AST scan. Use "Build Doc/Session Graph" instead.`, true);
    return;
  }
  await reindexKb(kb);
  await refreshGraph();
}

// ── system & CPU embedder observability tab ────────────────────────────────

async function jumpToSession(project, sessionId) {
  if (project && project !== currentProject()) {
    state.project = project;
    localStorage.setItem("sfoltire.project", project);
    const sel = $("#project-select");
    if (sel) sel.value = project;
  }
  state.selectedSession = String(sessionId || "");
  activateTab("sessions");
  await refreshSessions();
  if (state.selectedSession) {
    await loadMessages(state.selectedSession);
  }
  const target = $("#session-context-panel");
  if (target && !target.hidden) {
    target.scrollIntoView({ behavior: "smooth", block: "nearest" });
  } else {
    $("#messages")?.scrollIntoView({ behavior: "smooth", block: "nearest" });
  }
}

async function jumpToProjectBlocks(project) {
  if (project && project !== "*" && project !== currentProject()) {
    state.project = project;
    localStorage.setItem("sfoltire.project", project);
    const sel = $("#project-select");
    if (sel) sel.value = project;
  }
  activateTab("sessions");
  await refreshBlocks();
  $("#blocks-table")?.scrollIntoView({ behavior: "smooth", block: "nearest" });
}

async function refreshSystem() {
  const [data, embStatus] = await Promise.all([
    api("/v1/activity"),
    api("/v1/embedder/status").catch(() => null),
  ]);
  state.activity = data;
  if (embStatus) state.embedderStatus = embStatus;
  renderSystem();
}

let embedderPollTimer = null;
let systemBannerWidget = null;
const embedderStatusListeners = new Set();

function pruneDetachedEmbedderListeners() {
  for (const fn of Array.from(embedderStatusListeners)) {
    if (typeof fn._isDetached === "function" && fn._isDetached()) {
      embedderStatusListeners.delete(fn);
    }
  }
}

function notifyEmbedderListeners() {
  pruneDetachedEmbedderListeners();
  for (const fn of Array.from(embedderStatusListeners)) {
    try {
      fn(state.embedderStatus);
    } catch {
      // ignore detached listener errors
    }
  }
}

function isEmbedderInstallActive(st) {
  const s = String(st?.state || "");
  return s === "downloading" || s === "extracting" || s === "starting";
}

function stopEmbedderPolling() {
  if (embedderPollTimer !== null) {
    window.clearTimeout(embedderPollTimer);
    embedderPollTimer = null;
  }
}

function ensureEmbedderPolling() {
  if (embedderPollTimer !== null) return;
  const step = async () => {
    embedderPollTimer = null;
    if (document.hidden) {
      if (isEmbedderInstallActive(state.embedderStatus)) {
        embedderPollTimer = window.setTimeout(step, 2000);
      }
      return;
    }
    const prevState = state.embedderStatus?.state;
    try {
      const next = await background(() => api("/v1/embedder/status"));
      state.embedderStatus = next;
      notifyEmbedderListeners();
      if (prevState && prevState !== "ready" && next.state === "ready" && isEmbedderInstallActive({ state: prevState })) {
        toast(t("embed_inst_ready_toast"));
        refreshStatus().catch(() => {});
        if ($("#tab-system")?.classList.contains("active")) {
          refreshSystem().catch(() => {});
        }
      }
      if (isEmbedderInstallActive(next) && !(next.in_docker && next.state === "starting")) {
        embedderPollTimer = window.setTimeout(step, 900);
      }
    } catch {
      // stop fast loop on transient error
    }
  };
  embedderPollTimer = window.setTimeout(step, 700);
}

function createEmbedderInstallerWidget(opts = {}) {
  const subtleSystem = Boolean(opts.subtleSystem);
  const root = h("div", {});
  let wasConnected = false;
  let prevObservedState = state.embedderStatus?.state || null;
  let expandedWhileHealthy = false;
  let hiddenInSettings =
    !subtleSystem && localStorage.getItem("sfoltire.hideSettingsEmbedCard") === "1";

  const disableVectorsNow = async () => {
    await api("/v1/settings", {
      method: "POST",
      body: JSON.stringify({ embed_enabled: false }),
    });
    if (opts.inEmbedEn) opts.inEmbedEn.checked = false;
    toast(t("embed_inst_disabled_toast"));
    const fresh = await api("/v1/embedder/status").catch(() => null);
    if (fresh) state.embedderStatus = fresh;
    notifyEmbedderListeners();
    refreshStatus().catch(() => {});
    if ($("#tab-system")?.classList.contains("active")) refreshSystem().catch(() => {});
  };

  const renderCard = (st) => {
    if (root.isConnected) {
      wasConnected = true;
    } else if (wasConnected) {
      embedderStatusListeners.delete(renderCard);
      return;
    }
    if (!st) {
      root.replaceChildren();
      return;
    }
    const active = isEmbedderInstallActive(st) && !st.in_docker;
    if (active) hiddenInSettings = false;

    const transitionedToReady =
      prevObservedState &&
      prevObservedState !== "ready" &&
      isEmbedderInstallActive({ state: prevObservedState }) &&
      st.state === "ready";
    prevObservedState = st.state || null;

    if (transitionedToReady) {
      expandedWhileHealthy = false;
      if (st.preset && opts.inEmbedUrl) {
        if (st.embed_url) opts.inEmbedUrl.value = st.embed_url;
        if (opts.inEmbedEn) opts.inEmbedEn.checked = true;
        if (opts.inEmbedModel) {
          opts.inEmbedModel.value =
            st.preset === "ollama-qwen3" ? "qwen3-embedding:0.6b" : "auto";
        }
      }
    }

    if (!subtleSystem && hiddenInSettings) {
      root.replaceChildren(
        h(
          "div",
          { class: "row mb-14" },
          h(
            "button",
            {
              type: "button",
              class: "sm",
              onclick: () => {
                hiddenInSettings = false;
                localStorage.removeItem("sfoltire.hideSettingsEmbedCard");
                renderCard(state.embedderStatus || st);
              },
            },
            t("embed_inst_btn_show")
          )
        )
      );
      return;
    }

    const freeGb = st.free_disk_mb != null ? (Number(st.free_disk_mb) / 1024).toFixed(1) : null;
    const hasHealthyEmbedder = Boolean(st.embedder_ok && st.embed_enabled !== false);
    const activeModelLabel =
      st.active_model_id ||
      state.health?.embedding?.resolved_model ||
      state.health?.embedding?.model ||
      st.model_id ||
      "1024d";
    const activeMatchingPreset = hasHealthyEmbedder ? st.active_matching_preset || null : null;
    const shouldCollapseHealthy =
      hasHealthyEmbedder &&
      !active &&
      st.state !== "error" &&
      !expandedWhileHealthy;

    if (shouldCollapseHealthy) {
      const statusText =
        t("embed_inst_active_row").replace("{{model}}", activeModelLabel) +
        (st.embed_url ? ` · ${st.embed_url}` : "") +
        (freeGb ? " · " + t("embed_inst_disk_badge").replace("{{gb}}", freeGb) : "");
      root.replaceChildren(
        h(
          "div",
          {
            class:
              "embed-installer-card compact-ready" +
              (subtleSystem ? " subtle-system" : ""),
          },
          h(
            "div",
            { class: "embed-compact-status" },
            h("span", { class: "embed-live-dot", "aria-hidden": "true" }, "●"),
            h("span", {}, statusText)
          ),
          h(
            "button",
            {
              type: "button",
              class: "sm",
              onclick: () => {
                expandedWhileHealthy = true;
                if (activeMatchingPreset && state.selectedEmbedPreset === activeMatchingPreset) {
                  const catalog = Array.isArray(st.allowlisted_models) ? st.allowlisted_models : [];
                  const nextChoice = catalog.find(
                    (m) =>
                      m.preset !== activeMatchingPreset &&
                      !(m.requires_ollama && !st.ollama_detected)
                  );
                  if (nextChoice) {
                    state.selectedEmbedPreset = nextChoice.preset;
                  }
                }
                renderCard(state.embedderStatus || st);
              },
            },
            t("embed_inst_btn_change")
          )
        )
      );
      return;
    }

    const effectiveDisplayState =
      hasHealthyEmbedder && !active && st.state !== "error" ? "ready" : String(st.state || "idle");
    const stateKey = "embed_inst_state_" + effectiveDisplayState;
    const stateLabel = I18N.es[stateKey] ? t(stateKey) : effectiveDisplayState.toUpperCase();
    const stateTone =
      effectiveDisplayState === "ready"
        ? "assistant"
        : effectiveDisplayState === "error"
          ? "tool"
          : active
            ? "user"
            : "pruned";

    const collapseBtn =
      hasHealthyEmbedder && !active
        ? h(
            "button",
            {
              type: "button",
              class: "sm",
              onclick: () => {
                expandedWhileHealthy = false;
                renderCard(state.embedderStatus || st);
              },
            },
            t("embed_inst_btn_collapse")
          )
        : null;

    const dismissBtn = h(
      "button",
      {
        type: "button",
        class: "sm",
        title: t("embed_inst_dismiss"),
        disabled: active,
        onclick: () => {
          if (subtleSystem) {
            state.systemEmbedBannerDismissed = true;
            sessionStorage.setItem("sfoltire.hideSysEmbedBanner", "1");
            if (opts.onDismiss) opts.onDismiss();
          } else {
            hiddenInSettings = true;
            localStorage.setItem("sfoltire.hideSettingsEmbedCard", "1");
            renderCard(st);
          }
        },
      },
      "×"
    );
    const headControls = h("div", { class: "row" }, collapseBtn, dismissBtn);

    const detectedLocal = Array.isArray(st.detected_local_embedders)
      ? st.detected_local_embedders.filter((d) => !d.is_active)
      : [];
    const detectedNodes = detectedLocal.map((det) => {
      const adoptBtn = h(
        "button",
        {
          type: "button",
          class: "sm primary",
          disabled: active,
          onclick: async () => {
            if (
              hasHealthyEmbedder &&
              st.active_space_signature &&
              det.space_signature &&
              st.active_space_signature !== det.space_signature
            ) {
              const ok = window.confirm(
                t("embed_inst_confirm_space_switch")
                  .replace("{{from}}", st.active_space_signature)
                  .replace("{{to}}", det.space_signature)
              );
              if (!ok) return;
            }
            adoptBtn.disabled = true;
            try {
              const res = await api("/v1/embedder/adopt", {
                method: "POST",
                body: JSON.stringify({
                  url: det.url,
                  model: det.recommended_model || "auto",
                }),
              });
              if (opts.inEmbedUrl && res.embed_url) opts.inEmbedUrl.value = res.embed_url;
              if (opts.inEmbedEn) opts.inEmbedEn.checked = true;
              if (opts.inEmbedModel) opts.inEmbedModel.value = det.recommended_model || "auto";
              expandedWhileHealthy = false;
              toast(t("embed_inst_adopted_toast"));
              const fresh = await api("/v1/embedder/status");
              state.embedderStatus = fresh;
              notifyEmbedderListeners();
              refreshStatus().catch(() => {});
              if ($("#tab-system")?.classList.contains("active")) refreshSystem().catch(() => {});
            } catch (err) {
              adoptBtn.disabled = false;
              report(err);
            }
          },
        },
        t("embed_inst_btn_adopt")
      );
      return h(
        "div",
        { class: "embed-detected-banner" },
        h(
          "div",
          { class: "embed-compact-status" },
          h("span", { class: "embed-live-dot", "aria-hidden": "true" }, "●"),
          det.runtime ? badge(det.runtime, "user") : null,
          h(
            "span",
            {},
            t("embed_inst_detected_row")
              .replace("{{model}}", det.model_id || "1024d")
              .replace("{{url}}", det.url || "")
          )
        ),
        adoptBtn
      );
    });

    if (st.in_docker) {
      const dockerReady = Boolean(st.embedder_ok && st.embed_enabled);
      const statusBadgeText = !st.embed_enabled
        ? t("embed_inst_docker_disabled")
        : dockerReady
          ? t("embed_inst_docker_ready").replace("{{model}}", activeModelLabel)
          : t("embed_inst_docker_starting");
      const actions = [];
      if (opts.inEmbedUrl) {
        actions.push(
          h(
            "button",
            {
              type: "button",
              class: "sm",
              onclick: () => {
                opts.inEmbedUrl.focus();
                opts.inEmbedUrl.select();
              },
            },
            t("embed_inst_btn_ext_url")
          )
        );
      } else {
        actions.push(
          h(
            "button",
            {
              type: "button",
              class: "sm",
              onclick: () => openSettingsModal().catch(report),
            },
            t("embed_inst_open_settings")
          )
        );
      }
      if (st.embed_enabled) {
        actions.push(
          h(
            "button",
            {
              type: "button",
              class: "sm danger",
              onclick: () => disableVectorsNow().catch(report),
            },
            t("embed_inst_btn_disable")
          )
        );
      }

      root.replaceChildren(
        h(
          "div",
          { class: "embed-installer-card" + (subtleSystem ? " subtle-system" : "") },
          h(
            "div",
            { class: "embed-installer-head" },
            h(
              "div",
              { class: "embed-installer-title" },
              h("span", {}, t("embed_inst_docker_title")),
              badge(statusBadgeText, dockerReady ? "assistant" : st.embed_enabled ? "user" : "pruned"),
              st.embed_url ? h("span", { class: "mono muted" }, st.embed_url) : null
            ),
            headControls
          ),
          h(
            "p",
            { class: "muted" },
            t("embed_inst_docker_note").replace("{{url}}", st.embed_url || "http://embedder:8082")
          ),
          ...detectedNodes,
          !dockerReady && st.embed_enabled && detectedNodes.length === 0
            ? h("div", { class: "hint-box" }, t("embed_inst_docker_host_hint"))
            : null,
          h("div", { class: "row" }, ...actions)
        )
      );
      return;
    }

    const models = Array.isArray(st.allowlisted_models) ? st.allowlisted_models : [];
    if (
      state.selectedEmbedPreset === "ollama-qwen3" &&
      !st.ollama_detected &&
      !active
    ) {
      state.selectedEmbedPreset = "harrier-q4";
    }
    const minDisk = Number(st.min_required_disk_mb || 1536);
    const lowDisk = st.free_disk_mb != null && Number(st.free_disk_mb) < minDisk;
    const ramGb = st.total_ram_mb != null ? (Number(st.total_ram_mb) / 1024).toFixed(1) : null;

    const presetButtons = models.map((m) => {
      const unavailableOllama = Boolean(m.requires_ollama && !st.ollama_detected);
      const isSelected = state.selectedEmbedPreset === m.preset;
      const isCurrentlyActive = activeMatchingPreset === m.preset;
      return h(
        "button",
        {
          type: "button",
          class:
            "embed-preset-option" +
            (isSelected ? " selected" : "") +
            (isCurrentlyActive ? " active-running" : ""),
          disabled: active || unavailableOllama,
          onclick: () => {
            state.selectedEmbedPreset = m.preset;
            localStorage.setItem("sfoltire.embedPreset", m.preset);
            renderCard(st);
          },
        },
        h(
          "div",
          { class: "embed-preset-top" },
          h("span", { class: "embed-preset-name" }, m.label)
        ),
        h(
          "div",
          { class: "embed-preset-badges" },
          isCurrentlyActive ? badge(t("embed_inst_in_use"), "assistant") : null,
          !isCurrentlyActive && m.recommended
            ? badge("★ " + t("embed_inst_recommended"), "assistant")
            : null,
          badge(`~${num(m.approx_size_mb)} MB`, "user"),
          badge(`${m.dim || 1024}d · ${m.pooling}`),
          unavailableOllama ? badge(t("embed_inst_ollama_missing"), "tool") : null
        )
      );
    });

    const dlMb = (Number(st.bytes_downloaded || 0) / (1024 * 1024)).toFixed(1);
    const totMb = (Number(st.bytes_total || 0) / (1024 * 1024)).toFixed(1);
    const pctNum = Math.max(0, Math.min(100, Number(st.pct || 0)));
    const showProgress =
      active ||
      st.state === "error" ||
      (!hasHealthyEmbedder && st.state === "canceled") ||
      (st.state === "ready" && Boolean(st.preset) && Number(st.bytes_total || 0) > 0);

    const progressNode = showProgress
      ? h(
          "div",
          { class: "embed-progress-wrap" },
          h(
            "div",
            { class: "embed-progress-bar" },
            h("i", { style: `width:${pctNum.toFixed(1)}%` })
          ),
          h(
            "div",
            { class: "embed-progress-meta" },
            h("span", { class: st.state === "error" ? "bad-text" : "" }, st.message || stateLabel),
            Number(st.bytes_total || 0) > 0
              ? h("span", { class: "mono" }, `${dlMb} / ${totMb} MB (${pctNum.toFixed(1)}%)`)
              : h("span", { class: "mono" }, `${pctNum.toFixed(1)}%`)
          )
        )
      : null;

    const selectedAlreadyRunning =
      hasHealthyEmbedder && activeMatchingPreset === state.selectedEmbedPreset;

    const installBtn = h(
      "button",
      {
        type: "button",
        class: "primary",
        disabled: active || lowDisk || selectedAlreadyRunning,
        onclick: async () => {
          installBtn.disabled = true;
          try {
            const res = await api("/v1/embedder/install", {
              method: "POST",
              body: JSON.stringify({ preset: state.selectedEmbedPreset }),
            });
            if (res && res.adopted_existing) {
              if (opts.inEmbedUrl && res.embed_url) opts.inEmbedUrl.value = res.embed_url;
              if (opts.inEmbedEn) opts.inEmbedEn.checked = true;
              expandedWhileHealthy = false;
              toast(t("embed_inst_adopted_toast"));
            }
            const fresh = await api("/v1/embedder/status");
            state.embedderStatus = fresh;
            notifyEmbedderListeners();
            if (!res || !res.adopted_existing) {
              ensureEmbedderPolling();
            } else {
              refreshStatus().catch(() => {});
              if ($("#tab-system")?.classList.contains("active")) refreshSystem().catch(() => {});
            }
          } catch (err) {
            installBtn.disabled = false;
            report(err);
          }
        },
      },
      t(
        selectedAlreadyRunning
          ? "embed_inst_btn_already_active"
          : hasHealthyEmbedder
            ? "embed_inst_btn_switch"
            : "embed_inst_btn_install"
      )
    );

    const cancelBtn = active
      ? h(
          "button",
          {
            type: "button",
            class: "danger",
            onclick: async () => {
              cancelBtn.disabled = true;
              try {
                await api("/v1/embedder/cancel", { method: "POST" });
                stopEmbedderPolling();
                toast(t("embed_inst_canceled_toast"));
                const fresh = await api("/v1/embedder/status");
                state.embedderStatus = fresh;
                notifyEmbedderListeners();
              } catch (err) {
                report(err);
              }
            },
          },
          t("embed_inst_btn_cancel")
        )
      : null;

    root.replaceChildren(
      h(
        "div",
        { class: "embed-installer-card" + (subtleSystem ? " subtle-system" : "") },
        h(
          "div",
          { class: "embed-installer-head" },
          h(
            "div",
            { class: "embed-installer-title" },
            h("span", {}, t("embed_inst_title")),
            badge(stateLabel, stateTone),
            freeGb ? badge(t("embed_inst_disk_badge").replace("{{gb}}", freeGb)) : null
          ),
          headControls
        ),
        h("p", { class: "muted" }, t("embed_inst_sub")),
        ...detectedNodes,
        st.low_ram_advisory && ramGb
          ? h("div", { class: "hint-box warn" }, t("embed_inst_low_ram").replace("{{gb}}", ramGb))
          : null,
        lowDisk
          ? h(
              "div",
              { class: "hint-box bad" },
              t("embed_inst_low_disk")
                .replace("{{mb}}", num(st.free_disk_mb))
                .replace("{{min}}", num(minDisk))
            )
          : null,
        h("div", { class: "embed-preset-grid" }, ...presetButtons),
        progressNode,
        h("div", { class: "row" }, installBtn, cancelBtn)
      )
    );
  };

  renderCard._isDetached = () => wasConnected && !root.isConnected;
  pruneDetachedEmbedderListeners();
  embedderStatusListeners.add(renderCard);
  queueMicrotask(() => {
    if (root.isConnected) {
      wasConnected = true;
    }
  });
  if (state.embedderStatus) {
    renderCard(state.embedderStatus);
  }
  if (!opts.skipAutoFetch) {
    api("/v1/embedder/status")
      .then((fresh) => {
        state.embedderStatus = fresh;
        renderCard(fresh);
        if (isEmbedderInstallActive(fresh) && !fresh.in_docker) {
          ensureEmbedderPolling();
        }
      })
      .catch(() => {});
  }

  return { root, renderCard };
}

function renderSystem() {
  const data = state.activity;
  if (!data) return;
  const emb = data.embedder || {};
  const up = data.upstream || {};
  const pg = data.postgres || {};
  const gw = data.gateway || {};

  const sysBannerHost = $("#system-embedder-banner");
  if (sysBannerHost) {
    const st = state.embedderStatus;
    const activelyInstalling = isEmbedderInstallActive(st) && !st?.in_docker;
    const shouldShowBanner =
      activelyInstalling ||
      (!emb.ok && !state.systemEmbedBannerDismissed && (!st || st.embed_enabled !== false));
    if (shouldShowBanner && st) {
      sysBannerHost.hidden = false;
      if (!systemBannerWidget || !systemBannerWidget.root.isConnected) {
        systemBannerWidget = createEmbedderInstallerWidget({
          subtleSystem: true,
          skipAutoFetch: true,
          onDismiss: () => {
            sysBannerHost.hidden = true;
            sysBannerHost.replaceChildren();
            systemBannerWidget = null;
            pruneDetachedEmbedderListeners();
          },
        });
        sysBannerHost.replaceChildren(systemBannerWidget.root);
      } else {
        systemBannerWidget.renderCard(st);
      }
    } else {
      sysBannerHost.hidden = true;
      sysBannerHost.replaceChildren();
      systemBannerWidget = null;
      pruneDetachedEmbedderListeners();
    }
  }

  const cardsHost = $("#system-cards");
  if (cardsHost) {
    const cacheHitPct =
      emb.cache_entries && emb.cache_hits != null
        ? ` (${num(emb.cache_hits)} hits / ${num(emb.cache_entries)} cached)`
        : "";
    if (!up.model && !state.localServicesLoading && Date.now() - state.localServicesAt > 15000) {
      state.localServicesLoading = true;
      api("/v1/local-services")
        .then((res) => {
          state.localServices = res;
          state.localServicesAt = Date.now();
          state.localServicesLoading = false;
          if ($("#tab-system")?.classList.contains("active")) renderSystem();
        })
        .catch(() => {
          state.localServicesAt = Date.now();
          state.localServicesLoading = false;
        });
    }
    const sysDetectedLlms =
      !up.model && Array.isArray(state.localServices?.llms) ? state.localServices.llms : [];
    const sysLlmBanner = sysDetectedLlms.length
      ? h(
          "div",
          { class: "local-llm-strip" },
          h(
            "div",
            { class: "local-llm-head" },
            h("span", { class: "muted" }, t("local_llms_detected")),
            h(
              "button",
              {
                type: "button",
                class: "sm ghost",
                onclick: () => {
                  state.localServicesAt = 0;
                  renderSystem();
                },
              },
              "↻ " + t("local_llms_rescan")
            )
          ),
          ...sysDetectedLlms.map((llm) => {
            const extraModels =
              Number(llm.model_count || 1) > 1
                ? " " +
                  t("local_llms_models_count").replace("{{n}}", String(Number(llm.model_count) - 1))
                : "";
            const ctxNote = llm.max_ctx ? ` · ${num(llm.max_ctx)} tok` : "";
            return h(
              "div",
              { class: "local-llm-row" },
              h(
                "div",
                { class: "embed-compact-status" },
                h("span", { class: "embed-live-dot", "aria-hidden": "true" }, "●"),
                badge(llm.runtime || "LLM", "user"),
                h("span", { class: "mono" }, (llm.model_id || "model") + extraModels + ctxNote),
                h("span", { class: "muted mono" }, llm.url || "")
              ),
              h(
                "button",
                {
                  type: "button",
                  class: "sm primary",
                  onclick: async (ev) => {
                    const btn = ev.currentTarget;
                    btn.disabled = true;
                    try {
                      await api("/v1/settings", {
                        method: "POST",
                        body: JSON.stringify({
                          upstream_url: llm.url,
                          upstream_max_ctx: 0,
                        }),
                      });
                      toast(t("local_llms_applied_toast").replace("{{url}}", llm.url || ""));
                      state.localServicesAt = 0;
                      await refreshStatus();
                      await refreshSystem();
                    } catch (err) {
                      btn.disabled = false;
                      report(err);
                    }
                  },
                },
                t("local_llms_btn_use")
              )
            );
          })
        )
      : null;

    cardsHost.replaceChildren(
      h(
        "article",
        { class: "panel" },
        h(
          "div",
          { class: "panel-head" },
          h("h2", {}, "CPU / ONNX Embedder Service"),
          badge(emb.ok ? "ONLINE" : "OFFLINE", emb.ok ? "assistant" : "tool")
        ),
        metaList([
          ["Endpoint", emb.url || "disabled"],
          ["Model", emb.resolved_model && emb.configured_model && emb.resolved_model !== emb.configured_model ? `${emb.resolved_model} (auto-resolved from ${emb.configured_model})` : (emb.model || "—")],
          ["Family / Space", `${emb.model_family || "—"} · sig=${emb.space_signature || "—"}`],
          ["Last Embed Error", emb.last_error || "none"],
          ["Device", `${emb.device || "cpu"}`],
          ["RAM (RSS)", emb.rss_mb != null ? `${Number(emb.rss_mb).toFixed(1)} MB (${(Number(emb.rss_mb) / 1024).toFixed(2)} GB)` : "—"],
          ["CPU Threads", emb.threads != null ? num(emb.threads) : "—"],
          ["Vector Geometry", `${emb.requested_dim || 1024}d requested · ${emb.native_dim || 1024}d native -> PG halfvec(${emb.storage_dim || 1024})`],
          ["Max Input Tokens", emb.max_tokens != null ? num(emb.max_tokens) : "512"],
          ["Embedder Cache", emb.cache_entries != null ? `${num(emb.cache_entries)} entries${cacheHitPct}` : "—"],
          ["Gateway Embedded", `${num(emb.gateway_embedded_total || 0)} vectors (${num(emb.gateway_inflight_batches || 0)} batch in flight)`],
        ])
      ),
      h(
        "article",
        { class: "panel" },
        h(
          "div",
          { class: "panel-head" },
          h("h2", {}, "Upstream LLM & PostgreSQL Cross-Process Activity"),
          badge(up.model ? "READY" : "OFFLINE", up.model ? "assistant" : "tool")
        ),
        sysLlmBanner,
        metaList([
          ["Upstream URL", up.url || "—"],
          ["Loaded Model", up.model || "unreachable"],
          ["Context Ceiling", up.max_ctx ? `${num(up.max_ctx)} tok (ReFold watermark @ ${num(up.watermark_tokens)} tok)` : "auto-detect"],
          ["PostgreSQL", `${pg.url_masked || ""} (${mb(pg.size_bytes)})`],
          ["PG Connections", `${num(pg.active_queries)} active / ${num(pg.total_connections)} total`],
          ["Writes (last 60s)", `${num(pg.writes_60s)} total (${num(pg.messages_last_60s)} msgs · ${num(pg.blocks_last_60s)} blocks · ${num(pg.facts_last_60s)} facts)`],
          ["Latest MCP/DB Write", pg.last_write_project ? `${pg.last_write_project}${pg.last_write_agent ? " by " + pg.last_write_agent : ""} (${fmtTime(pg.last_write_at)})` : "quiet"],
          ["Gateway Totals", `${num(gw.total_proxy_requests || 0)} proxy turns · ${num(gw.total_rescues || 0)} rescues · ${num(gw.total_searches || 0)} hybrid searches · ${num(gw.total_mcp_calls || 0)} MCP calls`],
        ])
      )
    );
  }

  const qHost = $("#embed-queues-table");
  if (qHost) {
    const queues = data.embedding_queues?.by_project || [];
    const rows = queues.map((q) => {
      const pct1024 = q.total_blocks > 0 ? (100 * Number(q.native_1024_blocks || 0)) / Number(q.total_blocks) : 100;
      const needsWork = Number(q.pending_blocks || 0) > 0 || Number(q.legacy_dim_blocks || 0) > 0;
      return h(
        "tr",
        {},
        cell(q.project, "mono"),
        cell(num(q.total_blocks), "num"),
        cell(`${num(q.native_1024_blocks)} (${pct(pct1024)})`, "num"),
        cell(num(q.legacy_dim_blocks), "num"),
        cell(num(q.pending_blocks), "num"),
        h(
          "td",
          { class: "num" },
          h(
            "button",
            {
              type: "button",
              class: needsWork ? "sm primary" : "sm",
              onclick: () => triggerReembed(q.project).catch(report),
            },
            needsWork ? "Upgrade / Embed 1024d" : "Re-verify 1024d"
          )
        )
      );
    });
    qHost.replaceChildren(
      table(["project", "total blocks", "native 1024d", "legacy <1024d", "pending (NULL)", "action"], rows, "No blocks in database.", null, "embed-queues")
    );
  }

  const jHost = $("#jobs-container");
  if (jHost) {
    const activeReqs = gw.active_requests || [];
    const activeJobs = gw.active_jobs || [];
    const recentJobs = gw.recent_jobs || [];
    const items = [];

    for (const r of activeReqs) {
      const rawPhase = String(r.phase || "prefill");
      const phaseKey = "stream_phase_" + rawPhase;
      const phaseLabel = I18N.es[phaseKey] ? t(phaseKey) : rawPhase;
      const phaseTone =
        rawPhase === "thinking"
          ? "user"
          : rawPhase === "tool_call"
            ? "tool"
            : rawPhase === "content"
              ? "assistant"
              : "pruned";
      const recTok = Number(r.received_tokens || 0);
      const elapsedSec = Number(r.elapsed_ms || 0) / 1000;
      const liveRate =
        recTok > 0 && elapsedSec >= 0.4 ? ` · ${(recTok / elapsedSec).toFixed(1)} tok/s` : "";
      items.push(
        h(
          "div",
          {
            class: "msg job-card clickable",
            title: t("job_open_session_tip"),
            onclick: () => jumpToSession(r.project, r.session_id).catch(report),
          },
          h(
            "div",
            { class: "msg-head" },
            badge("LLM STREAM", "assistant"),
            h("strong", { class: "mono" }, `${r.project} · ${r.model}`),
            badge(phaseLabel, phaseTone),
            recTok > 0 ? badge(`~${num(recTok)} tok`, "assistant") : null,
            h("span", { class: "muted" }, `${elapsedSec.toFixed(1)}s elapsed${liveRate} · session ${String(r.session_id).slice(0, 8)}`)
          )
        )
      );
    }

    for (const j of [...activeJobs, ...recentJobs]) {
      const ratio = j.total > 0 ? Math.min(100, (100 * j.done) / j.total) : j.status === "completed" ? 100 : 15;
      items.push(
        h(
          "div",
          {
            class: "msg job-card clickable",
            title: t("job_open_kb_tip"),
            onclick: () => jumpToProjectBlocks(j.project).catch(report),
          },
          h(
            "div",
            { class: "msg-head" },
            badge(j.status.toUpperCase(), j.status === "running" ? "tool" : j.status === "completed" ? "assistant" : "pruned"),
            h("strong", { class: "mono" }, `#${j.id} ${j.kind} · ${j.project}`),
            h("span", {}, `${num(j.done)} / ${num(j.total)} (${ratio.toFixed(0)}%)`),
            h("span", { class: "muted" }, `${(Number(j.elapsed_ms || 0) / 1000).toFixed(1)}s`),
            j.message ? h("span", { class: "muted mono" }, j.message) : null
          ),
          h("div", { class: "job-bar" }, h("i", { style: `width:${ratio.toFixed(1)}%` }))
        )
      );
    }

    if (!items.length) {
      jHost.replaceChildren(h("div", { class: "empty" }, "No active proxy streams or background jobs."));
    } else {
      jHost.replaceChildren(...items);
    }
  }
}

// ── settings modal (LAN / Windows / i18n / ReFold) ─────────────────────────

async function copyToClipboard(text, label) {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
    } else {
      const area = document.createElement("textarea");
      area.value = text;
      area.setAttribute("readonly", "");
      area.style.position = "fixed";
      area.style.opacity = "0";
      document.body.appendChild(area);
      area.select();
      document.execCommand("copy");
      area.remove();
    }
    toast(t("connect_copied").replace("{{label}}", label));
  } catch (err) {
    toast(t("connect_copy_failed").replace("{{error}}", err.message), true);
  }
}

function buildAdditionalUpstreamsSection() {
  const listHost = h("div", { class: "upstreams-list" });
  const fallbackBox = h("div", { class: "hint-box warn", style: "display:none" });
  const addBox = h("div", { class: "upstream-add-box", style: "display:none" });

  const inAlias = h("input", {
    type: "text",
    placeholder: "openrouter",
    oninput: () => {
      const cleaned = inAlias.value.toLowerCase().replace(/[^a-z0-9_-]/g, "");
      if (inAlias.value !== cleaned) inAlias.value = cleaned;
    },
  });
  const inUrl = h("input", { type: "text", placeholder: "https://openrouter.ai/api/v1" });
  const inKey = h("input", { type: "password", placeholder: "CHANGE_ME (optional)" });
  const inCtx = h("input", { type: "number", min: "0", value: "0", title: "0 = auto-detect per model from /models catalog" });
  const inModel = h("input", { type: "text", placeholder: "anthropic/claude-sonnet-4 (optional)" });
  const inThinking = h(
    "select",
    {},
    h("option", { value: "" }, "auto"),
    h("option", { value: "openai_effort" }, "openai_effort (OpenAI / OpenRouter / vLLM)"),
    h("option", { value: "ollama" }, "ollama"),
    h("option", { value: "tabby" }, "tabby (TabbyAPI / ExLlama)"),
    h("option", { value: "llamacpp" }, "llamacpp (llama-server)"),
    h("option", { value: "none" }, "none")
  );

  const buildDraftSnippet = () => {
    const alias = (inAlias.value || "alias").trim() || "alias";
    const envKey = alias.replace(/[-.]/g, "_").toUpperCase();
    const lines = [
      `# sfoltire upstream: ${alias} (/u/${alias}/v1)`,
      `SFOLTIRE_UPSTREAM_${envKey}_URL=${inUrl.value.trim() || "https://openrouter.ai/api/v1"}`,
    ];
    if (inKey.value.trim()) lines.push(`SFOLTIRE_UPSTREAM_${envKey}_API_KEY=CHANGE_ME`);
    const ctx = Number(inCtx.value) || 0;
    if (ctx > 0) lines.push(`SFOLTIRE_UPSTREAM_${envKey}_MAX_CTX=${ctx}`);
    if (inModel.value.trim()) lines.push(`SFOLTIRE_UPSTREAM_${envKey}_MODEL=${inModel.value.trim()}`);
    if (inThinking.value) lines.push(`SFOLTIRE_UPSTREAM_${envKey}_THINKING_MODE=${inThinking.value}`);
    return lines.join("\n");
  };

  const renderList = (items) => {
    if (!items || !items.length) {
      listHost.replaceChildren(h("div", { class: "muted settings-note" }, t("upstreams_empty")));
      return;
    }
    const rows = items.map((u) => {
      const probeHint = h("div", { class: "hint-box probe-hint", style: "display:none" });
      const testBtn = h(
        "button",
        {
          type: "button",
          class: "sm",
          onclick: async () => {
            probeHint.style.display = "block";
            probeHint.classList.remove("bad", "warn");
            probeHint.textContent = t("btn_testing");
            try {
              const res = await api("/v1/settings/test", {
                method: "POST",
                body: JSON.stringify({ scope: "upstream", upstream_alias: u.alias }),
              });
              const r = res.upstream || {};
              const model = r.model || t("probe_model_missing");
              probeHint.textContent = r.ok
                ? t("probe_ok").replace("{{model}}", model) +
                  (r.latency_ms != null ? ` · ${r.latency_ms} ms` : "") +
                  (res.detected_max_ctx ? ` · ${t("probe_ctx").replace("{{ctx}}", num(res.detected_max_ctx))}` : "")
                : t("probe_unreachable");
              probeHint.classList.toggle("bad", !r.ok);
            } catch (err) {
              probeHint.textContent = t("probe_failed").replace("{{error}}", err.message);
              probeHint.classList.add("bad");
            }
          },
        },
        t("btn_test")
      );
      const copyEnvBtn = h(
        "button",
        {
          type: "button",
          class: "sm",
          onclick: () => copyToClipboard(u.env_snippet || "", `.env (${u.alias})`).catch(report),
        },
        t("upstreams_btn_copy_env")
      );
      const delBtn = h(
        "button",
        {
          type: "button",
          class: "sm danger",
          onclick: async () => {
            if (!window.confirm(t("upstreams_confirm_delete").replace("{{alias}}", u.alias))) return;
            const res = await api(`/v1/upstreams/${encodeURIComponent(u.alias)}`, { method: "DELETE" });
            toast(t("upstreams_deleted_ok").replace("{{alias}}", u.alias));
            renderList(res.upstreams || []);
          },
        },
        t("ctx_delete")
      );
      return h(
        "div",
        { class: "upstream-row" },
        h(
          "div",
          { class: "upstream-row-head" },
          h(
            "div",
            { class: "upstream-row-meta" },
            h("strong", { class: "mono" }, `/u/${u.alias}/v1`),
            h("span", { class: "muted mono" }, `→ ${u.url || u.base_url}`),
            badge(u.has_api_key ? t("upstreams_key_set") : t("upstreams_key_none"), u.has_api_key ? "assistant" : "pruned"),
            u.max_ctx ? badge(`max ${num(u.max_ctx)}`, "tool") : null,
            u.model ? badge(u.model, "user") : null
          ),
          h("div", { class: "upstream-row-actions" }, testBtn, copyEnvBtn, delBtn)
        ),
        probeHint
      );
    });
    listHost.replaceChildren(...rows);
  };

  const loadList = async () => {
    const res = await api("/v1/upstreams");
    renderList(res.upstreams || []);
  };

  const saveAliasBtn = h(
    "button",
    {
      type: "button",
      class: "sm primary",
      onclick: async () => {
        const payload = {
          alias: inAlias.value.trim(),
          url: inUrl.value.trim(),
          max_ctx: Number(inCtx.value) || 0,
          model: inModel.value.trim() || undefined,
          thinking_mode: inThinking.value || undefined,
        };
        if (inKey.value.trim()) payload.api_key = inKey.value.trim();
        const res = await api("/v1/upstreams", {
          method: "POST",
          body: JSON.stringify(payload),
        });
        inKey.value = "";
        renderList(res.upstreams || []);
        if (res.env_persisted === false && res.env_snippet) {
          fallbackBox.style.display = "block";
          fallbackBox.replaceChildren(
            h("div", {}, t("upstreams_saved_mem_only").replace("{{alias}}", res.upstream?.alias || payload.alias)),
            h("pre", { class: "code-block mt-8" }, res.env_snippet),
            h(
              "button",
              {
                type: "button",
                class: "sm mt-8",
                onclick: () => copyToClipboard(res.env_snippet, ".env").catch(report),
              },
              t("upstreams_btn_copy_env")
            )
          );
          toast(t("upstreams_saved_mem_only").replace("{{alias}}", res.upstream?.alias || payload.alias));
        } else {
          fallbackBox.style.display = "none";
          addBox.style.display = "none";
          inAlias.value = "";
          inUrl.value = "";
          inModel.value = "";
          inCtx.value = "0";
          toast(t("upstreams_saved_ok").replace("{{alias}}", res.upstream?.alias || payload.alias));
        }
      },
    },
    t("upstreams_btn_save_alias")
  );

  const copyDraftEnvBtn = h(
    "button",
    {
      type: "button",
      class: "sm",
      onclick: () => copyToClipboard(buildDraftSnippet(), ".env").catch(report),
    },
    t("upstreams_btn_copy_env")
  );

  addBox.replaceChildren(
    h(
      "div",
      { class: "form-grid compact" },
      h("label", { class: "field" }, t("upstreams_alias_label"), inAlias),
      h("label", { class: "field" }, t("upstreams_url_label"), inUrl),
      h("label", { class: "field" }, t("upstreams_key_label"), inKey),
      h("label", { class: "field" }, t("upstreams_ctx_label"), inCtx),
      h("label", { class: "field" }, t("upstreams_model_label"), inModel),
      h("label", { class: "field" }, t("upstreams_thinking_label"), inThinking)
    ),
    h("div", { class: "row mt-8" }, saveAliasBtn, copyDraftEnvBtn)
  );

  const toggleAddBtn = h(
    "button",
    {
      type: "button",
      class: "sm",
      onclick: () => {
        addBox.style.display = addBox.style.display === "none" ? "block" : "none";
      },
    },
    t("upstreams_btn_add")
  );

  loadList().catch(report);

  return h(
    "div",
    { class: "settings-section" },
    h(
      "div",
      { class: "upstream-row-head" },
      h("h3", {}, t("upstreams_section_title")),
      toggleAddBtn
    ),
    h("p", { class: "muted settings-note" }, t("upstreams_section_note")),
    listHost,
    fallbackBox,
    addBox
  );
}

async function openSettingsModal() {
  const s = await api("/v1/settings");

  const inUpstream = h("input", { type: "text", value: s.upstream_url || "", placeholder: "http://10.0.0.50:8080/v1" });
  const inMaxCtx = h("input", { type: "number", min: "0", value: String(s.upstream_max_ctx || 0), title: "0 = auto-detect from upstream server" });
  const inEmbedUrl = h("input", { type: "text", value: s.embed_url || "", placeholder: "http://10.0.0.50:8082/v1" });
  const inEmbedModel = h("input", { type: "text", value: s.embed_model || "" });
  const inEmbedDim = h("input", { type: "number", min: "64", max: "4096", value: String(s.embed_dim || 1024) });
  const inEmbedEn = h("input", { type: "checkbox", checked: Boolean(s.embed_enabled) });
  const inToken = h("input", { type: "password", value: state.token, placeholder: s.api_token_configured ? "(configured on server)" : "(optional for loopback)" });

  const inProject = h("input", { type: "text", value: s.project || "" });
  const inLang = h(
    "select",
    {},
    h("option", { value: "es" }, "Español"),
    h("option", { value: "en" }, "English"),
    h("option", { value: "pt" }, "Português"),
    h("option", { value: "zh" }, "中文")
  );
  inLang.value = I18N[s.ui_lang] ? s.ui_lang : state.lang;

  const inDateFmt = h(
    "select",
    {},
    h("option", { value: "24h" }, "24h (DD/MM/YYYY HH:mm:ss)"),
    h("option", { value: "iso" }, "ISO (YYYY-MM-DD HH:mm:ss)"),
    h("option", { value: "us" }, "US (MM/DD/YYYY hh:mm AM/PM)")
  );
  inDateFmt.value = s.date_format || state.dateFormat || "24h";

  const hystErr = h("div", { class: "hint-box bad", style: "display:none" }, t("settings_hysteresis_error"));
  const clearHystError = () => { hystErr.style.display = "none"; };
  const inActPct = h("input", { type: "number", step: "0.05", min: "0", max: "1", value: String(Number(s.refold_activate_pct ?? 0.45).toFixed(2)), oninput: clearHystError });
  const inLowPct = h("input", { type: "number", step: "0.05", min: "0", max: "1", value: String(Number(s.refold_low_pct ?? 0.25).toFixed(2)), oninput: clearHystError });
  const inCrush = h("input", { type: "number", min: "0", step: "500", value: String(s.admission_crush_chars ?? 4000) });
  const inStride = h("input", { type: "number", min: "1", max: "32", value: String(s.refold_stride ?? 3) });
  const inTailTruth = h("input", { type: "checkbox", checked: Boolean(s.tail_truth) });
  const inRescue = h("input", { type: "checkbox", checked: Boolean(s.length_rescue) });
  const inContract = h("input", { type: "checkbox", checked: s.contract_guard !== false });
  const inLoop = h("input", { type: "checkbox", checked: Boolean(s.loop_break) });
  const inCoord = h("input", { type: "checkbox", checked: Boolean(s.coordinated_epoch) });

  const upHint = h("div", { class: "hint-box probe-hint", style: "display:none" });
  const embedHint = h("div", { class: "hint-box probe-hint", style: "display:none" });

  const probe = async (target) => {
    const box = target === "upstream" ? upHint : embedHint;
    box.style.display = "block";
    box.classList.remove("bad", "warn");
    box.textContent = t("btn_testing");
    const body =
      target === "upstream"
        ? { scope: target, upstream_url: inUpstream.value.trim() }
        : {
            scope: target,
            embed_url: inEmbedUrl.value.trim(),
            embed_model: inEmbedModel.value.trim(),
            embed_dim: Number(inEmbedDim.value) || 1024,
          };
    try {
      const res = await api("/v1/settings/test", { method: "POST", body: JSON.stringify(body) });
      const r = (target === "upstream" ? res.upstream : res.embedder) || {};
      const model = r.model || t("probe_model_missing");
      box.textContent = r.ok
        ? t("probe_ok").replace("{{model}}", model) + (r.latency_ms != null ? " · " + r.latency_ms + " ms" : "")
        : t("probe_unreachable");
      box.classList.toggle("bad", !r.ok);
      if (target === "upstream" && r.ok) {
        const detected = Number(res.detected_max_ctx) || 0;
        if (detected > 0) {
          box.textContent += " · " + t("probe_ctx").replace("{{ctx}}", num(detected));
        }
        // Context-mismatch feedback: a non-zero Max Context Override above the
        // probed runtime window (e.g. 131072 vs an Ollama load of 32768) means
        // the runtime will reject prompts past its real ceiling.
        const override = Number(inMaxCtx.value) || 0;
        if (override > 0 && detected > 0 && override > detected) {
          box.classList.add("warn");
          box.textContent +=
            " · " +
            t("probe_ctx_mismatch")
              .replace("{{override}}", num(override))
              .replace("{{detected}}", num(detected));
        }
      }
    } catch (err) {
      box.textContent = t("probe_failed").replace("{{error}}", err.message);
      box.classList.add("bad");
    }
  };

  const testUpstream = h(
    "button",
    { type: "button", class: "sm", onclick: () => probe("upstream").catch(report) },
    t("btn_test")
  );
  const testEmbed = h(
    "button",
    { type: "button", class: "sm", onclick: () => probe("embedder").catch(report) },
    t("btn_test")
  );

  const localLlmBox = h("div", { class: "local-llm-strip", style: "display:none" });
  const loadLocalLlms = async (forceRefresh = false) => {
    try {
      const data = await api("/v1/local-services" + (forceRefresh ? "?refresh=1" : ""));
      const llms = Array.isArray(data?.llms) ? data.llms : [];
      if (!llms.length) {
        localLlmBox.style.display = "none";
        localLlmBox.replaceChildren();
        return;
      }
      const rescanBtn = h(
        "button",
        {
          type: "button",
          class: "sm ghost",
          onclick: () => {
            rescanBtn.disabled = true;
            loadLocalLlms(true).finally(() => {
              rescanBtn.disabled = false;
            });
          },
        },
        "↻ " + t("local_llms_rescan")
      );
      const rows = llms.map((llm) => {
        const extraModels =
          Number(llm.model_count || 1) > 1
            ? " " + t("local_llms_models_count").replace("{{n}}", String(Number(llm.model_count) - 1))
            : "";
        const ctxNote = llm.max_ctx ? ` · ${num(llm.max_ctx)} tok` : "";
        const isCurrent =
          llm.is_active ||
          inUpstream.value.trim().replace(/\/+$/, "") === String(llm.url || "").replace(/\/+$/, "");
        return h(
          "div",
          { class: "local-llm-row" },
          h(
            "div",
            { class: "embed-compact-status" },
            h("span", { class: "embed-live-dot", "aria-hidden": "true" }, "●"),
            badge(llm.runtime || "LLM", "user"),
            h("span", { class: "mono" }, (llm.model_id || "model") + extraModels + ctxNote),
            h("span", { class: "muted mono" }, llm.url || "")
          ),
          isCurrent
            ? badge(t("embed_inst_in_use"), "assistant")
            : h(
                "button",
                {
                  type: "button",
                  class: "sm",
                  onclick: () => {
                    inUpstream.value = llm.url || "";
                    inMaxCtx.value = "0";
                    probe("upstream").catch(report);
                    loadLocalLlms(false);
                  },
                },
                t("local_llms_btn_use")
              )
        );
      });
      localLlmBox.style.display = "flex";
      localLlmBox.replaceChildren(
        h(
          "div",
          { class: "local-llm-head" },
          h("span", { class: "muted" }, t("local_llms_detected")),
          rescanBtn
        ),
        ...rows
      );
    } catch {
      localLlmBox.style.display = "none";
    }
  };
  loadLocalLlms(false);

  const form = h(
    "form",
    {
      onsubmit: async (ev) => {
        ev.preventDefault();
        state.token = inToken.value.trim();
        if (state.token) localStorage.setItem("sfoltire.token", state.token);
        else localStorage.removeItem("sfoltire.token");

        const actPct = Number(inActPct.value);
        const lowPct = Number(inLowPct.value);
        if (actPct > 0 && lowPct > 0 && lowPct >= actPct) {
          hystErr.style.display = "block";
          inLowPct.focus();
          return;
        }
        clearHystError();

        const patch = {
          upstream_url: inUpstream.value.trim(),
          upstream_max_ctx: Number(inMaxCtx.value) || 0,
          embed_url: inEmbedUrl.value.trim(),
          embed_model: inEmbedModel.value.trim(),
          embed_dim: Number(inEmbedDim.value) || 1024,
          embed_enabled: inEmbedEn.checked,
          project: inProject.value.trim(),
          ui_lang: inLang.value,
          date_format: inDateFmt.value,
          refold_activate_pct: actPct,
          refold_low_pct: lowPct,
          admission_crush_chars: Number(inCrush.value),
          refold_stride: Number(inStride.value),
          tail_truth: inTailTruth.checked,
          length_rescue: inRescue.checked,
          contract_guard: inContract.checked,
          loop_break: inLoop.checked,
          coordinated_epoch: inCoord.checked,
        };
        await api("/v1/settings", { method: "POST", body: JSON.stringify(patch) });
        state.lang = inLang.value;
        state.dateFormat = inDateFmt.value;
        localStorage.setItem("sfoltire.lang", state.lang);
        localStorage.setItem("sfoltire.dateFormat", state.dateFormat);
        applyI18n();
        $("#modal-root").replaceChildren();
        toast("Settings saved and applied live.");
        await refreshVisible();
      },
    },
    h(
      "div",
      { class: "about-card" },
      h("h3", {}, `sfoltire v${state.health?.version || "0.1.0"}`),
      h("div", { class: "about-tagline" }, t("tagline")),
      metaList([
        [t("about_version"), `v${state.health?.version || "0.1.0"}`],
        [t("about_stack"), `Rust / Axum · PostgreSQL 17 + pgvector · ${state.health?.embedding?.resolved_model || state.health?.embedding?.model || "OpenAI-compat embedder"}`],
        ["Gateway Bind", s.bind],
        ["PostgreSQL (env/.env)", s.database_url_masked],
        ["Detected Max Context", s.detected_max_ctx ? `${num(s.detected_max_ctx)} tok` : "auto"],
        ["PG Vector Column", `halfvec(${s.storage_embed_dim || 1024}) (smaller models auto zero-padded)`],
      ])
    ),
    h(
      "div",
      { class: "settings-section" },
      h("h3", {}, "1. LAN / Local Service Connections"),
      createEmbedderInstallerWidget({
        subtleSystem: false,
        inEmbedUrl,
        inEmbedModel,
        inEmbedEn,
      }).root,
      h("p", { class: "muted settings-note" }, t("settings_db_note")),
      h(
        "div",
        { class: "form-grid" },
        h(
          "div",
          { class: "field" },
          h("span", {}, "Upstream OpenAI URL (TabbyAPI / llama.cpp / vLLM / Ollama)"),
          h("div", { class: "input-row" }, inUpstream, testUpstream),
          upHint,
          localLlmBox
        ),
        h("label", { class: "field" }, "Max Context Override (0 = auto-detect)", inMaxCtx),
        h(
          "div",
          { class: "field" },
          h("span", {}, "Embedder URL (Harrier / Qwen3 / Ollama, local or LAN)"),
          h("div", { class: "input-row" }, inEmbedUrl, testEmbed),
          embedHint
        ),
        h("label", { class: "field" }, "Embedder Model ID", inEmbedModel),
        h("label", { class: "field" }, "Embedder Dimension (1024 native recommended)", inEmbedDim),
        h("label", { class: "field" }, "Browser Bearer Token (SFOLTIRE_API_TOKEN / SFOLTIRE_API_KEY)", inToken),
        h("label", { class: "toggle inline" }, inEmbedEn, "Enable Vector Embedder")
      )
    ),
    buildAdditionalUpstreamsSection(),
    h(
      "div",
      { class: "settings-section" },
      h("h3", {}, "2. Interface, Language & Default Knowledge Base"),
      h(
        "div",
        { class: "form-grid compact" },
        h("label", { class: "field" }, "Default Project / KB", inProject),
        h("label", { class: "field" }, "UI Language", inLang),
        h("label", { class: "field" }, "Timestamp Format", inDateFmt)
      ),
      h(
        "div",
        { class: "row mt-8" },
        h(
          "button",
          {
            type: "button",
            onclick: () => resetUserLayout(),
          },
          t("btn_reset_layout")
        )
      )
    ),
    h(
      "div",
      { class: "settings-section" },
      h("h3", {}, "3. ReFold Hysteresis, Tail Pins & Rescue Engine"),
      h(
        "div",
        { class: "form-grid" },
        h("label", { class: "field" }, "High-Watermark activate_pct (0.45 = 45% of max_ctx)", inActPct),
        h("label", { class: "field" }, "Low-Watermark target_low_pct (0.25 = 25% of max_ctx)", inLowPct),
        hystErr,
        h("label", { class: "field" }, "Admission Crush Threshold (chars)", inCrush),
        h("label", { class: "field" }, "Milestone Stride", inStride),
        h("label", { class: "toggle inline" }, inTailTruth, "Tail Truth & Live Pins (0% KV invalidation)"),
        h("label", { class: "toggle inline" }, inCoord, "Coordinated Epoch Flushing"),
        h("label", { class: "toggle inline" }, inRescue, "Blank Length Rescue (Non-Stream & Stream)"),
        h("label", { class: "toggle inline" }, inContract, "Deterministic Syntax, Drift & Semantic Guards"),
        h("label", { class: "toggle inline" }, inLoop, "Semantic Reasoning Loop Break")
      )
    ),
    h(
      "div",
      { class: "row mt-16" },
      h("button", { type: "submit", class: "primary" }, "Save & Apply Live")
    )
  );

  openModal(t("settings_modal_title"), form);
}

// ── connect clients & MCP modal ────────────────────────────────────────────

async function openConnectModal() {
  let health = state.health;
  if (!health) {
    try {
      health = await api("/health");
    } catch {
      // keep whatever cached health is available
    }
  }
  // S1: runtime info (exe_path, exe_dir, cwd, in_docker, gateway_url,
  // skill_url) now lives behind the authenticated GET /v1/runtime endpoint;
  // /health no longer carries any of it. Degrade gracefully on failure.
  let runtime = null;
  let runtimeError = "";
  try {
    runtime = await api("/v1/runtime");
  } catch (err) {
    runtimeError = err && err.message ? err.message : String(err);
  }
  runtime = runtime || {};

  // S2: prefer the origin-derived proxy URL (correct on custom ports and LAN
  // access); only fall back to the server-reported gateway_url when the page
  // is not served over http(s). The hardcoded :8083 fallback is removed.
  const origin = window.location && window.location.origin ? String(window.location.origin) : "";
  const originProxy = origin.startsWith("http") ? origin + "/v1" : "";
  const gatewayUrl = originProxy || runtime.gateway_url || "";
  const endpoint = gatewayUrl.replace(/^https?:\/\//, "").replace(/\/v1$/, "");
  const inDocker = runtime.in_docker === true;
  const containerName = (runtime && runtime.container_name) || "sfoltire";
  const exe = runtime.exe_path || "<path to sfoltire>";
  // JD-A-002: prefer exe_dir over cwd — the MCP JSON must pin the directory
  // holding sfoltire.exe and .env (matching integrate.rs), even when `serve`
  // was launched from an unrelated directory such as C:\Windows\System32.
  const cwd = runtime.exe_dir || runtime.cwd || "<sfoltire directory>";
  const model =
    (health && (health.upstream_model || (health.upstream && health.upstream.model))) ||
    "<model-id>";

  const mcpJson = JSON.stringify(
    inDocker
      ? { mcpServers: { sfoltire: { command: "docker", args: ["exec", "-i", containerName, "sfoltire", "mcp"] } } }
      : { mcpServers: { sfoltire: { command: exe, args: ["mcp"], cwd } } },
    null,
    2
  );
  const openCodeJson = JSON.stringify(
    {
      $schema: "https://opencode.ai/config.json",
      mcp: {
        servers: {
          sfoltire: inDocker
            ? {
                type: "local",
                command: ["docker", "exec", "-i", containerName, "sfoltire", "mcp"],
                protocol: "legacy",
              }
            : {
                type: "local",
                command: [exe, "mcp"],
                cwd,
                protocol: "legacy",
              },
        },
      },
      providers: {
        sfoltire: {
          name: "sfoltire",
          package: "@opencode/ai/providers/openai-compatible",
          settings: { baseURL: gatewayUrl },
          discovery: { format: "openai" },
          models: { [model]: {} },
        },
      },
    },
    null,
    2
  );
  const openWebUiJson = JSON.stringify(
    { base_url: gatewayUrl, api_key: "local", model },
    null,
    2
  );
  const baseOrigin = gatewayUrl.replace(/\/v1$/, "") || origin || "<origin>";
  const activeKb = currentProject() || "sfoltire";
  const detectedCtxStr = String(effectiveMaxCtx() || 131072);
  const claudeSettingsSnippet = JSON.stringify(
    {
      env: {
        ANTHROPIC_BASE_URL: baseOrigin,
        ANTHROPIC_API_KEY: "",
        ANTHROPIC_AUTH_TOKEN: "sfoltire-local",
        ANTHROPIC_MODEL: model,
        ANTHROPIC_DEFAULT_OPUS_MODEL: model,
        ANTHROPIC_DEFAULT_SONNET_MODEL: model,
        ANTHROPIC_DEFAULT_HAIKU_MODEL: model,
        CLAUDE_CODE_SUBAGENT_MODEL: model,
        CLAUDE_CODE_MAX_CONTEXT_TOKENS: detectedCtxStr,
        CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT: "1",
      },
    },
    null,
    2
  );
  const httpMcpSnippet = [
    "# 1. Streamable HTTP MCP (Claude Code CLI & project-scoped KB)",
    `claude mcp add --transport http --scope user sfoltire ${baseOrigin}/mcp`,
    `# Project-scoped MCP URL: ${baseOrigin}/p/${activeKb}/mcp`,
    "",
    "# 2. OpenCode V2 Streamable HTTP MCP (opencode.json -> mcp.servers.sfoltire)",
    JSON.stringify(
      {
        $schema: "https://opencode.ai/config.json",
        mcp: {
          servers: {
            sfoltire: {
              type: "remote",
              url: `${baseOrigin}/mcp`,
              oauth: false,
              protocol: "legacy",
            },
          },
        },
      },
      null,
      2
    ),
    "",
    "# 3. Claude Code local (~/.claude/settings.json — ANTHROPIC_BASE_URL without /v1)",
    claudeSettingsSnippet,
    "",
    "# 4. Codex CLI / OpenAI Responses translator (/v1/responses)",
    `OPENAI_BASE_URL=${baseOrigin}/v1`,
  ].join("\n");

  const cloudSnippet = [
    "# 1. Gateway environment (.env) — client Authorization headers also pass through in-memory",
    "SFOLTIRE_UPSTREAMS='{\"openrouter\":{\"base_url\":\"https://openrouter.ai/api/v1\",\"max_ctx\":131072}}'",
    "SFOLTIRE_UPSTREAM_OPENROUTER_API_KEY=CHANGE_ME",
    "",
    "# 2. OpenCode V2 (opencode.json) — route cloud chat traffic through sfoltire",
    JSON.stringify(
      {
        $schema: "https://opencode.ai/config.json",
        providers: {
          "sfoltire-openrouter": {
            name: "sfoltire → OpenRouter",
            package: "@opencode/ai/providers/openai-compatible",
            settings: {
              baseURL: `${baseOrigin}/u/openrouter/v1`,
              apiKey: "CHANGE_ME",
            },
            discovery: { format: "openai" },
            models: {
              "anthropic/claude-sonnet-4": { name: "Claude Sonnet 4 (via sfoltire)" },
            },
          },
        },
      },
      null,
      2
    ),
    "",
    `# Project-scoped variant: ${baseOrigin}/p/your-project/u/openrouter/v1`,
    "# (MCP alone only exposes tools; setting baseURL unlocks ReFold, EpochPolicy, Live Pins, and Sessions logs.)",
  ].join("\n");

  const tabs = [
    {
      id: "mcp",
      label: t("connect_tab_mcp"),
      note: t(inDocker ? "connect_note_mcp_docker" : "connect_note_mcp_native"),
      json: mcpJson,
    },
    {
      id: "http_mcp",
      label: t("connect_tab_http_mcp"),
      note: t("connect_note_http_mcp"),
      json: httpMcpSnippet,
    },
    {
      id: "cloud",
      label: t("connect_tab_cloud"),
      note: t("connect_note_cloud"),
      json: cloudSnippet,
    },
    {
      id: "opencode",
      label: t("connect_tab_opencode"),
      note: t("connect_note_opencode"),
      json: openCodeJson,
    },
    {
      id: "openwebui",
      label: t("connect_tab_openwebui"),
      note: t("connect_note_openwebui"),
      json: openWebUiJson,
    },
  ];

  const copyText = copyToClipboard;

  const stage = h("div", {});
  const tabBar = h("div", { class: "tab-strip" });
  const buttons = tabs.map((tab) =>
    h("button", { type: "button", "data-tab": tab.id }, tab.label)
  );
  const render = (tab) => {
    buttons.forEach((b) => b.classList.toggle("active", b.dataset.tab === tab.id));
    stage.replaceChildren(
      h("p", { class: "muted" }, tab.note),
      h("pre", { class: "code-block" }, tab.json),
      h(
        "div",
        { class: "row mt-16" },
        h(
          "button",
          { type: "button", class: "primary", onclick: () => copyText(tab.json, tab.label).catch(report) },
          t("connect_copy_json")
        )
      )
    );
  };
  buttons.forEach((button, index) => {
    button.addEventListener("click", () => render(tabs[index]));
  });
  tabBar.replaceChildren(...buttons);

  const body = h(
    "div",
    {},
    h(
      "div",
      { class: "hint-box" },
      h(
        "div",
        { class: "row" },
        h("strong", {}, t("connect_proxy_url") + ": "),
        h("span", { class: "mono" }, gatewayUrl),
        h(
          "button",
          { type: "button", class: "sm", onclick: () => copyText(gatewayUrl, t("connect_proxy_url")).catch(report) },
          t("connect_copy_url")
        )
      ),
      h("br"),
      h("span", { class: "mono" }, t("connect_flow_hint").replace("{{endpoint}}", endpoint))
    ),
    runtimeError
      ? h(
          "p",
          { class: "muted settings-note" },
          t("connect_runtime_failed").replace("{{error}}", runtimeError)
        )
      : null,
    inDocker
      ? h("p", { class: "muted settings-note" }, t("connect_docker_note").replaceAll("{{container}}", containerName))
      : null,
    h(
      "p",
      { class: "muted" },
      inDocker
        ? t("connect_endpoint_line_docker")
            .replace("{{endpoint}}", endpoint)
            .replaceAll("{{container}}", containerName)
        : t("connect_endpoint_line")
            .replace("{{endpoint}}", endpoint)
            .replace("{{exe}}", exe)
            .replace("{{cwd}}", cwd)
    ),
    tabBar,
    stage,
    h(
      "div",
      { class: "row mt-16" },
      h(
        "a",
        { class: "button-like", href: "/skills/sfoltire/SKILL.md", download: "SKILL.md" },
        t("connect_skill_download")
      )
    )
  );

  openModal(t("connect_modal_title"), body);
  render(tabs[0]);
}

// ── live diagnostics ───────────────────────────────────────────────────────

function diagnosticsView(data) {
  const postgres = data.postgres || {};
  const harrier = data.harrier || {};
  const tabby = data.tabby || {};
  const search = data.search || {};

  const rows = [
    h(
      "tr",
      {},
      h("td", {}, "PostgreSQL 17"),
      h("td", { class: postgres.ok ? "ok-text" : "bad-text" }, postgres.ok ? "ok" : "fail"),
      cell(
        postgres.ok
          ? `v${postgres.version} · pgvector ${postgres.pgvector || "?"} · HNSW ${ms(postgres.hnsw_ms)} (${num(postgres.hnsw_rows)} rows)`
          : postgres.error || "unreachable"
      )
    ),
    h(
      "tr",
      {},
      h("td", {}, "Embedder"),
      h("td", { class: harrier.ok ? "ok-text" : "bad-text" }, harrier.ok ? "ok" : "fail"),
      cell(
        harrier.ok
          ? `${ms(harrier.latency_ms)} · ${num(harrier.dim)}d -> halfvec(${harrier.storage_dim || 1024}) · L2 ${Number(harrier.l2_norm).toFixed(4)}`
          : harrier.error || "disabled"
      )
    ),
    h(
      "tr",
      {},
      h("td", {}, "Upstream LLM"),
      h("td", { class: tabby.ok ? "ok-text" : "bad-text" }, tabby.ok ? "ok" : "fail"),
      cell(tabby.ok ? `${ms(tabby.latency_ms)} · ${tabby.model}` : tabby.error || "unreachable")
    ),
    h(
      "tr",
      {},
      h("td", {}, "4-Leg Hybrid Search"),
      h("td", { class: search.ok ? "ok-text" : "bad-text" }, search.ok ? "ok" : "fail"),
      cell(
        search.ok
          ? `${ms(search.total_ms)} total · embed ${ms(search.query_embed_ms)} · fts ${ms(search.fts_ms)} · trgm ${ms(search.trgm_ms)} · vec ${ms(search.vector_ms)} · ppr ${ms(search.ppr_ms)} · ${num(search.hits)} hits`
          : search.error || "failed"
      )
    ),
  ];

  return h(
    "div",
    {},
    h("p", { class: data.ok ? "ok-text" : "bad-text" }, `status: ${data.status}`),
    h("div", { class: "table-wrap" }, h("table", { class: "diag-table" }, h("tbody", {}, ...rows)))
  );
}

async function runDiagnostics() {
  const button = $("#run-diagnostics");
  button.disabled = true;
  try {
    const data = await api("/v1/diagnostics", { method: "POST" });
    openModal("Live Self-Check", diagnosticsView(data));
  } catch (error) {
    report(error);
  } finally {
    button.disabled = false;
  }
}

// ── modal + theme + tabs + adaptive polling ────────────────────────────────

function openModal(title, body) {
  const root = $("#modal-root");
  const close = () => {
    root.replaceChildren();
    document.removeEventListener("keydown", onKey);
  };
  const onKey = (event) => {
    if (event.key === "Escape") close();
  };
  const overlay = h(
    "div",
    { class: "overlay" },
    h(
      "div",
      { class: "modal", role: "dialog", "aria-modal": "true" },
      h(
        "div",
        { class: "modal-head" },
        h("h2", { text: title }),
        h("button", { onclick: close, "aria-label": "Close" }, "×")
      ),
      h("div", { class: "modal-body" }, body)
    )
  );
  overlay.addEventListener("click", (event) => {
    if (event.target === overlay) close();
  });
  root.replaceChildren(overlay);
  document.addEventListener("keydown", onKey);
}

function applyTheme(theme) {
  state.theme = theme;
  document.documentElement.dataset.theme = theme;
  localStorage.setItem("sfoltire.theme", theme);
  const lbl = $("#theme-label");
  if (lbl) lbl.textContent = t(theme === "dark" ? "theme_to_light" : "theme_to_dark");
}

function applySidebarLayout() {
  const app = $("#app");
  const toggle = $("#sidebar-toggle");
  if (!app) return;
  const narrow = window.matchMedia("(max-width: 1100px)").matches;
  app.classList.toggle("is-narrow", narrow);
  const stored = localStorage.getItem("sfoltire.sidebarCollapsed");
  const collapsed = narrow ? state.sidebarCollapsed !== false : stored === "1";
  app.classList.toggle("is-collapsed", collapsed);
  if (toggle) toggle.setAttribute("aria-expanded", collapsed ? "false" : "true");
}

function activateTab(tabName) {
  $$("#tabs button").forEach((b) => b.classList.toggle("active", b.dataset.tab === tabName));
  $$(".tab").forEach((sec) => sec.classList.toggle("active", sec.id === "tab-" + tabName));
  if (tabName === "sessions") {
    refreshSessions().catch(report);
    refreshBlocks().catch(report);
  } else if (tabName === "truth") {
    refreshTruth().catch(report);
  } else if (tabName === "kbs") {
    refreshKnowledgeBases().catch(report);
  } else if (tabName === "compare") {
    syncCompareProjectOptions();
  } else if (tabName === "graph") {
    syncGraphProjectOptions();
    refreshGraph().catch(report);
  } else if (tabName === "system") {
    refreshSystem().catch(report);
  }
}

async function refreshVisible() {
  if (document.hidden) return;
  await background(async () => {
    await refreshStatus();
    const active = document.querySelector(".tab.active");
    const id = active ? active.id : "";
    const jobs = [];
    if (id === "tab-sessions") {
      jobs.push(refreshSessions(), refreshBlocks());
      if (state.selectedSession) jobs.push(loadMessages(state.selectedSession, true));
    } else if (id === "tab-truth") {
      jobs.push(refreshTruth());
    } else if (id === "tab-kbs") {
      jobs.push(refreshKnowledgeBases());
    } else if (id === "tab-graph") {
      jobs.push(refreshGraph());
    } else if (id === "tab-system") {
      jobs.push(refreshSystem());
    } else if (
      id === "tab-search" &&
      state.searchActive &&
      state.lastSearch &&
      Date.now() - state.lastSearchAt >= REFRESH_MS.searchStale
    ) {
      jobs.push(executeSearch(state.lastSearch, true));
    }
    await Promise.allSettled(jobs);
  });
}

function nextPollDelay() {
  const onSystem = $("#tab-system")?.classList.contains("active");
  const onTruth = $("#tab-truth")?.classList.contains("active");
  if (isGatewayBusy() || onSystem || onTruth) {
    return Math.min(REFRESH_MS.busy || 2000, 2500);
  }
  return REFRESH_MS.base;
}

function scheduleRefresh(delay) {
  if (refreshTimer !== null) window.clearTimeout(refreshTimer);
  refreshTimer = null;
  if (!state.auto) return;
  refreshTimer = window.setTimeout(() => {
    tick().catch(() => {});
  }, Math.max(0, delay));
}

async function tick() {
  if (!state.auto || document.hidden) {
    stopAutoRefresh();
    return;
  }
  if (refreshing) {
    scheduleRefresh(2000);
    return;
  }
  refreshing = true;
  try {
    await refreshVisible();
    state.failures = 0;
    scheduleRefresh(nextPollDelay());
  } catch {
    state.failures = Math.min(state.failures + 1, 4);
    scheduleRefresh(Math.min(REFRESH_MS.max, REFRESH_MS.base * 2 ** state.failures));
  } finally {
    refreshing = false;
  }
}

function startAutoRefresh() {
  scheduleRefresh(500);
}

function stopAutoRefresh() {
  if (refreshTimer !== null) window.clearTimeout(refreshTimer);
  refreshTimer = null;
}

function wire() {
  applyTheme(state.theme);
  applyI18n();
  applySidebarLayout();
  wirePanelHeightPersistence();
  wireSessionsSplitter();
  wireMiddleClickPan();
  wireContextMenu();
  $("#auto-refresh").checked = state.auto;

  const syncSessionsRangeUi = () => {
    $$("#sessions-range button").forEach((btn) => {
      btn.classList.toggle("active", (btn.dataset.range || "all") === state.sessionsRange);
    });
  };
  syncSessionsRangeUi();
  $$("#sessions-range button").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.sessionsRange = btn.dataset.range || "all";
      state.sessionsLimit = 0;
      localStorage.setItem("sfoltire.sessionsRange", state.sessionsRange);
      syncSessionsRangeUi();
      refreshSessions().catch(report);
    });
  });

  $("#sidebar-toggle")?.addEventListener("click", () => {
    const app = $("#app");
    if (!app) return;
    const next = !app.classList.contains("is-collapsed");
    state.sidebarCollapsed = next;
    if (!window.matchMedia("(max-width: 1100px)").matches) {
      localStorage.setItem("sfoltire.sidebarCollapsed", next ? "1" : "0");
    }
    applySidebarLayout();
  });
  window.matchMedia("(max-width: 1100px)").addEventListener("change", () => {
    state.sidebarCollapsed = undefined;
    applySidebarLayout();
  });

  $("#toggle-theme").addEventListener("click", () => {
    applyTheme(state.theme === "dark" ? "light" : "dark");
  });

  $("#lang-select").addEventListener("change", (ev) => {
    state.lang = ev.target.value;
    state.langSyncedOnce = true;
    localStorage.setItem("sfoltire.lang", state.lang);
    applyI18n();
    renderSessions();
    renderBlocks();
    renderTruth();
    renderKnowledgeBases();
    renderSystem();
    if ($("#tab-graph")?.classList.contains("active")) refreshGraph().catch(() => {});
    api("/v1/settings", { method: "POST", body: JSON.stringify({ ui_lang: state.lang }) }).catch(() => {});
  });

  $("#open-settings").addEventListener("click", () => openSettingsModal().catch(report));
  const connectBtn = $("#connect-clients");
  if (connectBtn) connectBtn.addEventListener("click", () => openConnectModal().catch(report));
  $("#sb-flags-btn").addEventListener("click", () => openSettingsModal().catch(report));
  $("#activity-pill").addEventListener("click", () => activateTab("system"));
  $("#live-status")?.addEventListener("click", () => refreshVisible().catch(report));

  document.addEventListener("visibilitychange", () => {
    if (document.hidden) {
      stopAutoRefresh();
    } else if (state.auto) {
      scheduleRefresh(0);
    }
  });

  $("#auto-refresh").addEventListener("change", (event) => {
    state.auto = event.target.checked;
    localStorage.setItem("sfoltire.auto", state.auto ? "1" : "0");
    if (state.auto) startAutoRefresh();
    else stopAutoRefresh();
  });

  $("#project-select").addEventListener("change", (event) => {
    selectProject(event.target.value);
  });

  $$("#tabs button").forEach((button) => {
    button.addEventListener("click", () => {
      activateTab(button.dataset.tab);
      if (window.matchMedia("(max-width: 1100px)").matches) {
        state.sidebarCollapsed = true;
        applySidebarLayout();
      }
    });
  });

  $("#refresh-sessions").addEventListener("click", () => refreshSessions().catch(report));
  $("#clear-sessions").addEventListener("click", () => clearSessions().catch(report));
  $("#export-session-json").addEventListener("click", () => exportSession("json").catch(report));
  $("#export-session-md").addEventListener("click", () => exportSession("md").catch(report));
  $$("#msg-role-chips button").forEach((button) => {
    button.addEventListener("click", () => {
      state.msgRoleFilter = button.dataset.role || "";
      $$("#msg-role-chips button").forEach((other) => other.classList.toggle("active", other === button));
      renderMessages();
    });
  });
  $("#msg-only-pruned").addEventListener("change", (event) => {
    state.msgOnlyPruned = event.target.checked;
    renderMessages();
  });
  $("#msg-search").addEventListener("input", (event) => {
    state.msgQuery = event.target.value;
    renderMessages();
  });
  $("#refresh-blocks").addEventListener("click", () => refreshBlocks().catch(report));
  $("#block-kind").addEventListener("change", () => refreshBlocks().catch(report));
  $("#reindex-project").addEventListener("click", () => reindexProject());
  $("#run-diagnostics").addEventListener("click", () => runDiagnostics());
  $("#generate-report").addEventListener("click", () => generateReport());

  $("#search-form").addEventListener("submit", runSearch);
  $("#search-global").addEventListener("change", (ev) => {
    const projInput = $("#search-project");
    if (projInput) projInput.disabled = ev.target.checked;
  });
  $("#clear-search").addEventListener("click", clearSearchView);
  $("#truth-apply-filter").addEventListener("click", () => refreshTruth().catch(report));
  $("#truth-status").addEventListener("change", () => refreshTruth().catch(report));
  $("#truth-include-revoked")?.addEventListener("change", () => refreshTruth().catch(report));
  ["#truth-subject", "#truth-limit"].forEach((sel) => {
    const el = $(sel);
    if (el) {
      el.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter") {
          ev.preventDefault();
          refreshTruth().catch(report);
        }
      });
    }
  });
  $("#refresh-truth").addEventListener("click", () => refreshTruth().catch(report));
  $("#preset-live-pin").addEventListener("click", () => {
    $("#report-predicate").value = "pin";
    $("#report-status").value = "VERIFIED_TRUE";
    if (!$("#report-subject").value.trim()) $("#report-subject").value = currentProject() || "global";
    $("#report-value").focus();
  });
  $("#report-form").addEventListener("submit", submitFact);

  $("#refresh-kbs").addEventListener("click", () => refreshKnowledgeBases().catch(report));
  $("#reset-db").addEventListener("click", () => resetEntireDb().catch(report));
  $("#kb-form").addEventListener("submit", submitKbForm);
  $("#cmp-kb-a").addEventListener("change", () => loadCompareSessions("a").catch(report));
  $("#cmp-kb-b").addEventListener("change", () => loadCompareSessions("b").catch(report));
  $("#run-compare").addEventListener("click", () => runCompare());
  $("#clear-compare").addEventListener("click", clearCompareView);

  $("#graph-kb-select").addEventListener("change", () => refreshGraph().catch(report));
  $("#refresh-graph").addEventListener("click", () => refreshGraph().catch(report));
  $("#build-doc-graph").addEventListener("click", () => {
    const proj = $("#graph-kb-select")?.value || currentProject();
    if (proj) triggerDocGraph(proj).catch(report);
  });
  $("#rebuild-ast-graph").addEventListener("click", () => rebuildAstGraphForSelection().catch(report));

  $("#refresh-system").addEventListener("click", () => refreshSystem().catch(report));
  $("#reembed-all-1024").addEventListener("click", () => triggerReembed("*").catch(report));
}

function boot() {
  wire();
  refreshStatus()
    .then(() => {
      $("#search-project").value = currentProject();
      return Promise.all([refreshSessions(), refreshBlocks()]);
    })
    .catch(report)
    .finally(() => {
      if (state.auto) startAutoRefresh();
    });
}

boot();
