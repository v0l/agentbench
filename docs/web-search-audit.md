# web_search audit, before and after

The 69 distinct `web_search` queries recorded in `agentbench.db` that had no `domains`
filter, each run once through the old pipeline and twice through the new one, from this
machine (an Irish IP) with no search API keys configured.

- **Before**: the shipped code (DuckDuckGo html, then Bing, then Brave, first engine with any
  hits wins, Firefox user agent). DuckDuckGo answered 202 or 403 to every query after the
  first two, so nearly every answer was Bing's.
- **After**: keyed providers (none configured), GitHub, Hugging Face, crates.io, arXiv and
  Stack Overflow when the query names code, a model or a site, then DuckDuckGo, DuckDuckGo
  lite, Bing and Brave as a text browser, with the relevance gate and the shorter and quoted
  query variants. Run 1 is spaced like normal use; in run 2 DuckDuckGo started answering 403
  after about 30 queries of the batch, which shows the honest empty answer.

| | relevant | home page only | junk | empty |
|---|---|---|---|---|
| before | 6 | 16 | 47 | 0 |
| after, run 1 | 65 | 0 | 0 | 4 |
| after, run 2 (DuckDuckGo throttled) | 55 | 0 | 0 | 14 |

"Home page only" is the right company's front page with nothing on the question (Revolut's
home for a Merchant API payout question, vLLM's home for a `deepseek_v41` source question).
Junk is a result about something else. After, every first result was read by hand and
concerns the query; the 6 queries that went in with a `domains` filter are left out because
the before run did not filter.

An empty answer says "no relevant results", names each engine that failed and why
(`DuckDuckGo: 403, blocked`, `Brave: 429, rate limited`) and which query variants returned
only unrelated pages.

Engines seen from this machine: DuckDuckGo html and lite answer a text browser user agent
(`Lynx`) but challenge the Firefox one the tool used to send; they rate limit after a burst.
Bing answers everything, but for long or rare queries it returns pages chosen by IP location
(Irish news, shops, other languages), which the gate drops. Brave's HTML page answers 429.
The keyless developer APIs (GitHub, Hugging Face, crates.io, PyPI, arXiv, Stack Exchange) all
answer.

The saved Bing junk pages and DuckDuckGo good pages are fixtures in
`crates/agent-core/tests/fixtures/web/`, checked by `web::fixtures` tests. The live run is
`WEB_AUDIT_QUERIES=queries.jsonl cargo test -p agent-core --lib web::search::tests::live_audit -- --ignored --nocapture`.

| query | before (first result) | after, run 1 | after, run 2 |
|---|---|---|---|
| ds4 antirez DeepSeek inference engine offloading run model larger than VRAM | relevant: GitHub - antirez/ds4: DeepSeek 4 Flash and PRO local inference engine ... | GitHub - antirez/ds4: DeepSeek 4 Flash and PRO local inference engine ... [DuckD | GitHub - antirez/ds4: DeepSeek 4 Flash and PRO local inference engine ... [DuckD |
| TurboQuant KV cache quantization Google 3-bit | relevant: TurboQuant: What 3-Bit KV Caches Actually Mean for Your Inference Stack | Google TurboQuant, Paper, Tools, Benchmarks & Framework Status [DuckDuckGo] | Google TurboQuant, Paper, Tools, Benchmarks & Framework Status [DuckDuckGo] |
| TurboQuant arxiv KV cache vector quantization polar rotation near-optimal distor | junk: UNAWARES / English meaning - Cambridge Dictionary | TurboQuant: 3-Bit KV Cache via PolarQuant + QJL (ICLR 2026) [DuckDuckGo] | TurboQuant: 3-Bit KV Cache via PolarQuant + QJL (ICLR 2026) [DuckDuckGo] |
| anthropic skill-creator SKILL.md best practices agent skills | home page only: Home \ Anthropic | Equipping agents with Agent Skills \ Anthropic [DuckDuckGo] | Equipping agents with Agent Skills \ Anthropic [DuckDuckGo] |
| Content-Signal robots.txt "search=yes" "ai-train=no" "ai-input" syntax | junk: Je ne trouve plus mes contacts facebook [Résolu] - Forum Facebook | Can one robots.txt rule stop AI training? What the new signal actually ... [Bing | Can one robots.txt rule stop AI training? What the new signal actually ... [Bing |
| mesh-llm distributed inference layers across machines github | junk: Medical Subject Headings - Home Page | Mesh LLM: pooling the GPUs you already have with peer-to-peer inference [DuckDuc | Mesh LLM: pooling the GPUs you already have with peer-to-peer inference [DuckDuc |
| "mesh-llm" LLM inference pool GPUs pipeline split | junk: Medical Subject Headings - Home Page | Mesh LLM - GitHub [DuckDuckGo lite] | no relevant results |
| RIPE database inetnum geofeed attribute "unknown attribute" remarks geofeed | junk: Vestibular/Ocular-Motor Screening (VOMS) for Concussion | Queries for IP Networks / RIPE Database docs [DuckDuckGo lite] (via 'ripe databa | no relevant results |
| instanttensor fast model loading safetensors GPU | junk: The One Wiki to Rule Them All | GitHub - scitix/InstantTensor: An ultra-fast, distributed Safetensors ... [DuckD | GitHub - scitix/InstantTensor: An ultra-fast, distributed Safetensors ... [DuckD |
| Revolut Merchant API payout to card saved payment method credit card payouts | home page only: Revolut / All-in-one Finance App for your Money / Revolut Ireland | revolut-client/USAGE.md at master · fintech-sdk/revolut-client [DuckDuckGo] | revolut-client/USAGE.md at master · fintech-sdk/revolut-client [DuckDuckGo] |
| Revolut Merchant API refund order endpoint payouts external bank account "card"  | home page only: Revolut / All-in-one Finance App for your Money / Revolut Ireland | Revolut API, Docs, Pricing & OpenAPI / APIs.io [DuckDuckGo] | Revolut API, Docs, Pricing & OpenAPI / APIs.io [DuckDuckGo] |
| Revolut Business API counterparty "Confirmation of Payee" OR "account name check | home page only: Revolut / All-in-one Finance App for your Money / Revolut Ireland | Validate an account name (CoP) / Business API - Postman [Bing] | Validate an account name (CoP) / Business API - Postman [Bing] |
| ingress-nginx CVE November 2026 | home page only: Ingress / Kubernetes | 10 NGINX Vulnerabilities Disclosed: CVEs, Impact & Fixes (2026) [DuckDuckGo] | 10 NGINX Vulnerabilities Disclosed: CVEs, Impact & Fixes (2026) [DuckDuckGo] |
| nginx CVE-2026 vulnerability released patch | junk: Google Chrome, Download the fast, secure browser from Google | nginx news: 2026 [DuckDuckGo] | nginx news: 2026 [DuckDuckGo] |
| best open weights model 1M context November 2026 vLLM 192GB | junk: Best Menswear / Premium Irish Menswear Since 1948 / Casual | Open Source LLM Comparison Table (2026) - ComputingForGeeks [DuckDuckGo] | vLLM Delivers Day-0 Support for Kimi K3.1 Pro / vLLM Blog [DuckDuckGo] |
| "Apex Payments" payment gateway company | junk: FLOWERS（游戏） - 知乎 | About, Payments shouldn't be the hard part / Apex Payments [DuckDuckGo lite] | no relevant results |
| "Apex Payments" merchant processing OR "payment processing" | junk: touchCare - Log In - epicCare | Apex Pay Solutions - Payment Solutions Built for Growth [Bing] | Apex Pay Solutions - Payment Solutions Built for Growth [Bing] |
| "ApexPay" payments | junk: 彭博和路透在全球金融市场的价值分别如何？如何理解这类金融数据、 … | High-Risk Payment Processing, Approved Where Others Decline / ApexPay [DuckDuckG | High-Risk Payment Processing, Approved Where Others Decline / ApexPay [Bing] |
| "Strata Pay" OR "StrataPay" payments | junk: Strata - Construction Project Controls, Digital PMO & 4D Visualisation | StrataPay Home Page [Bing] | StrataPay Home Page [Bing] |
| APEXX Global payment orchestration platform | junk: Power Platform and Copilot Studio real-world case studies - Power ... | Payment Orchestration Platform / APEXX Global [DuckDuckGo] | no relevant results |
| nginx RCE vulnerability CVE November 2026 fixed version | junk: ChatGPT | NGINX2Root (CVE-2026-123007): Affected Versions, How to Check and Fix ... [DuckD | no relevant results |
| routstr kind 38421 provider announcement event tags spec NIP | junk: Paying employees' tax to Revenue | Add NIP-91: Routstr Provider Discoverability#1987 - GitHub [DuckDuckGo] | no relevant results |
| Cloudflare Email Service send email REST API transactional docs | home page only: Cloudflare: Build for the agent era | REST API · Cloudflare Email Service docs [DuckDuckGo] | no relevant results |
| Victron MK2 protocol VE.Bus settings write read "Interfacing with VE.Bus product | junk: Speedtest by Ookla - The Global Broadband Speed Test | Data communication with Victron Energy products [Bing] | Data communication with Victron Energy products [Bing] |
| Victron VE.Direct HEX protocol MPPT settings registers pdf open source implement | junk: Създаване на канал в YouTube | Victron VE.Direct HEX Protocol Python Library - GitHub [DuckDuckGo] | vedirect (Rust crate) [crates.io] |
| vllm phi4_mini_json tool parser functools Phi-4-mini function calling format | home page only: vLLM | [Rust Frontend] Add Phi-4 mini JSON tool parser - vllm-project/vllm / Prhub [Duc | vllm-project/vllm: vllm/tool_parsers/__init__.py [GitHub code] |
| WiX v5 Files element Include "**" ComponentGroup Directory attribute harvest dir | junk: Wix.com - The platform trusted by millions of businesses | File element / WiX v5 Docs - velopack.github.io [Bing] | File element / WiX v5 Docs - velopack.github.io [Bing] |
| higurashi-ai Haru-4B speech to speech model | junk: Higurashi When They Cry - Wikipedia | Haru 4B, Full-duplex speech AI / higurashi [DuckDuckGo] | higurashi-ai/Haru-4B [Hugging Face] |
| TensorFold compiler Metal kernels "Tensor Fold" | junk: Je ne trouve plus mes contacts facebook [Résolu] - Forum Facebook | TensorFold: Zig inference server for Apple Silicon Metal and NVIDIA ... [Bing] | TensorFold: Zig inference server for Apple Silicon Metal and NVIDIA ... [Bing] |
| TensorFold GPU kernel compiler fusion Metal CUDA github | junk: Brandable Domains for Sale - NamePros | GitHub - ashhart/TensorFold: LLM Inference Engine for Metal, CUDA and ... [DuckD | no relevant results |
| "tensorfold" LLM inference compiler fuses kernels | junk: Test de personnalité : Quel membre du groupe « Twice » es-tu | GitHub - ashhart/TensorFold: LLM Inference Engine for Metal, CUDA and ... [DuckD | no relevant results |
| Mirage persistent kernel mega-kernel LLM inference compiler superoptimizer | junk: iPhone users bombarded with O365 login prompts - Microsoft 365 | GitHub - mirage-project/mirage: Mirage Persistent Kernel: Compiling ... [DuckDuc | no relevant results |
| luminal Rust ML compiler search-based kernel fusion CUDA Metal | junk: Jeff Barger - BUSINESS and CORPORATE DEVELOPMENT PROFESSIONAL / LinkedIn | luminal_cuda, ML/AI/statistics in Rust // Lib.rs [DuckDuckGo] | no relevant results |
| CubeCL Rust GPU kernel language CUDA wgpu Metal Burn | junk: Achète des puzzles de seconde main - Vinted | CubeCL: Multi-Platform GPU Compute for Rust / Ryan Orban [DuckDuckGo] | CubeCL: Multi-Platform GPU Compute for Rust / Ryan Orban [DuckDuckGo] |
| tinygrad Metal backend renderer MSL codegen fusion beam search | junk: Membuat Channel YouTube | Intro - tinygrad docs [DuckDuckGo] | Intro - tinygrad docs [DuckDuckGo] |
| tinygrad codegen UOp rewrite renderer Metal MSL "BEAM" search kernel optimizatio | junk: Integrated DNA Technologies / IDT | Kernel Optimization (BEAM Search and Heuristics) [DuckDuckGo] | Kernel Optimization (BEAM Search and Heuristics) [DuckDuckGo] |
| Hidet OR TileLang OR "Triton" LLM kernel compiler vs FlashInfer hand-written ker | junk: ChatGPT aboneliğinizi iptal etme - OpenAI Help Center | How XLA Compiles Deep Learning Models to GPU Kernels: Fusion, cuBLAS ... [DuckDu | Writing High-Performance Kernels in TileLang, from GEMM to MLA [Bing] |
| open source UDS ODX database ECU diagnostic routines manufacturer DTC free githu | junk: &Open Home | EcuBus-Pro Review: Open-Source ECU Diagnostic Tool [DuckDuckGo] | EcuBus-Pro Review: Open-Source ECU Diagnostic Tool [DuckDuckGo] |
| open source OBD DTC code database JSON github all manufacturers license | junk: &Open Home | GitHub - sathya1495/obd2-dtc-database: Free, open-source database of ... [DuckDu | GitHub - sathya1495/obd2-dtc-database: Free, open-source database of ... [DuckDu |
| XTOOL A30M VCI protocol ELM327 compatible Bluetooth chip teardown | junk: Irish Historical Society | OBD2 bluetooth adapter question - OBDLink MX+ vs. XTOOL A30M ? [DuckDuckGo] | OBD2 bluetooth adapter question - OBDLink MX+ vs. XTOOL A30M ? [DuckDuckGo] |
| "A30M" xtooltech VCI bluetooth dongle works with torque ELM327 | junk: Change your screen resolution and layout in Windows | no relevant results | OBD2 bluetooth adapter question - OBDLink MX+ vs. XTOOL A30M ? [DuckDuckGo] |
| xtool A30M "Anyscan" VCI reverse engineering protocol | junk: 为什么免费的课程管理系统 Moodle 在国内高校一直没能成气候？ | no relevant results | XTOOL ANYSCAN A30M USER MANUAL Pdf Download / ManualsLib [DuckDuckGo] |
| XTOOL A30M bidirectional scanner Bluetooth VCI Android app review specifications | junk: Amgen Scholars Program / ETH Zurich | XTOOL A30M OBD2 Scanner Review: Pros, Cons & Verdict [DuckDuckGo] | XTOOL A30M OBD2 Scanner Review: Pros, Cons & Verdict [DuckDuckGo] |
| xtool a30m obd2 scanner bluetooth "A30M" bidirectional | junk: Jane Owen - The Housing Forum | XTOOL A30M V2.0 Bidirectional OBD2 Scanner Kit, Wireless Car Diagnostic ... [Duc | XTOOL A30M V2.0 Bidirectional OBD2 Scanner Kit, Wireless Car … [Bing] |
| Allstric OBD2 scanner Bluetooth ELM327 | junk: Donegal Daily - News as it happens across Donegal | Allstric® OBD2 Scanner Bluetooth, Diagnostic Machine for All Cars ... [DuckDuckG | Allstric® OBD2 Scanner Bluetooth, Diagnostic Machine for All Cars ... [DuckDuckG |
| open source ECU simulator UDS CAN emulator ISO 14229 server simulation | relevant: zombieCraig/uds-server: CAN UDS Simulator and Fuzzer - GitHub | xaloqi-tester · PyPI [DuckDuckGo] | xaloqi-tester · PyPI [DuckDuckGo] |
| ELM327 emulator open source ecu simulator obd2 github ICSim restbus simulation o | junk: Stephanie of Talmberg - Kingdom Come: Deliverance Wiki | GitHub - iUnreallx/ELM327-Emulator: A lightweight C++ simulator for ... [DuckDuc | GitHub - iUnreallx/ELM327-Emulator: A lightweight C++ simulator for ... [DuckDuc |
| RTÉ Radio 1 longwave 252 kHz switched off | junk: Lord Maria Fetish Porn Videos & Clips for Sale - Clips4sale | RTÉ Radio 1 to cease Longwave broadcasts - Digital Radio Choice [DuckDuckGo] | RTÉ Radio 1 to cease Longwave broadcasts - Digital Radio Choice [DuckDuckGo] |
| Storm Éowyn power outages how many customers how long restoration ESB Networks w | home page only: Met Éireann - The Irish Meteorological Service | PDF ESB Networks Storm Éowyn Review [DuckDuckGo] | PDF ESB Networks Storm Éowyn Review [DuckDuckGo] |
| Ireland government household emergency preparedness guide 72 hours what to stock | junk: Ireland - Wikipedia | PDF Be Emergency Ready - assets.gov.ie [DuckDuckGo] | PDF Be Emergency Ready - assets.gov.ie [DuckDuckGo] |
| gov.ie "be prepared" household emergency guide Ireland 72 hours Department of De | home page only: Government of Ireland: Welcome to gov.ie | Being Prepared - Gov.ie [DuckDuckGo] | Office of Emergency Planning - Gov.ie [Bing] |
| EPA Ireland private wells E. coli contaminated percentage Focus on Private Water | relevant: EPA-Drinking-Water-Quality-Private-Supplies-Report-2025 | EPA Report: 60,000 People in Ireland Drink From Unregistered, Untested ... [Duck | EPA Report: 60,000 People in Ireland Drink From Unregistered, Untested ... [Duck |
| ESB Networks storm outage Ireland longest outage days Storm Éowyn customers with | relevant: ESB Networks Storm Éowyn Review | Electricity, water and broadband outages across country - RTÉ [DuckDuckGo] | Electricity, water and broadband outages across country - RTÉ [DuckDuckGo] |
| ESB Networks standby generator changeover switch requirements domestic customer  | home page only: ESB Corporate | Standby generators - ESB Networks [DuckDuckGo] | Standby generators - ESB Networks [DuckDuckGo] |
| Ireland is it legal for homeowner to do own electrical work Safe Electric RECI c | junk: Ireland - Wikipedia | Notifiable Electrical Works Ireland: Do You Need a Cert? [DuckDuckGo] | Notifiable Electrical Works Ireland: Do You Need a Cert? [DuckDuckGo] |
| Ireland marked gas oil green diesel use in generator Revenue rules kerosene heat | junk: Ireland - Wikipedia | Tax Code - Tuesday, 4 Jul 2023 - Parliamentary Questions (33rd Dáil ... [DuckDuc | Tax Code - Tuesday, 4 Jul 2023 - Parliamentary Questions (33rd Dáil ... [DuckDuc |
| EPA Ireland river water quality Q value River Boyne Navan station Blackwater Kel | home page only: EPA - Home / Environmental Protection Agency | EPA publishes water quality Q-value results for rivers surveyed in 2022 ... [Duc | EPA publishes water quality Q-value results for rivers surveyed in 2022 ... [Duc |
| Navan water supply scheme Uisce Éireann source Boyne treatment plant Dunshaughli | junk: Business travel & expense management platform - Navan | PDF Site Visit Report - epa.ie [DuckDuckGo] | PDF Site Visit Report - epa.ie [DuckDuckGo] |
| gov.ie household emergency preparedness 72 hours guidance Ireland "Preparing for | home page only: Government of Ireland: Welcome to gov.ie | no relevant results | no relevant results |
| River Boyne Navan water quality status moderate good WFD Boyne catchment EPA 202 | junk: River Island - Fashion Clothing for Women, Men, Boys and Girls | no relevant results | no relevant results |
| Navan Regional Water Supply Scheme Uisce Éireann Boyne abstraction Dunshaughlin  | junk: Business travel & expense management platform - Navan | PDF Uisce Éireann Strategic Infrastructure Development Water Supply Project ...  | PDF Uisce Éireann Strategic Infrastructure Development Water Supply Project ...  |
| "Boyne" Navan "Q value" OR "ecological status" river EPA monitoring station Meat | junk: hotmail acc forced update into gmail account. All emails now gone, no ... | Boyne / Navan Weir - Real-Time Streamflow, Water Level & Temperature [DuckDuckGo | no relevant results |
| Meath farm shops farmers market Navan Dunshaughlin Kilmessan local produce beef  | home page only: County Meath - Meath County Council providing Council, Business … | Food Producers, Farm Shops & Markets in Meath / FarmFinder Ireland [DuckDuckGo] | Swainstown Farm / Kilmessan Farm Shop Meath / Fresh Local Produce [DuckDuckGo] |
| vLLM deepseek_v41 compressor ratio 1 kv_source_layer_ids | home page only: vLLM | compressor - vLLM [DuckDuckGo] | compressor - vLLM [DuckDuckGo] |
| EPA Water Quality in Ireland 2024 rivers Q-value satisfactory percent Boyne catc | home page only: EPA - Home / Environmental Protection Agency | EPA: Water Quality in Ireland 2019-2024 - Catchments.ie [DuckDuckGo] | EPA: Water Quality in Ireland 2019-2024 - Catchments.ie [DuckDuckGo] |
| Meath County Council flooding Navan Boyne Blackwater flood relief scheme Navan F | home page only: County Meath - Meath County Council providing Council, Business … | PDF County Meath [DuckDuckGo] | PDF County Meath [DuckDuckGo] |
| Our Lady's Hospital Navan emergency department closed injury unit opening hours  | junk: OUR / English meaning - Cambridge Dictionary | Our Lady's Hospital Navan Emergency Department - HSE.ie [DuckDuckGo] | Our Lady's Hospital Navan Emergency Department - HSE.ie [DuckDuckGo] |
| Kilmessan Co Meath water supply group water scheme or Uisce Éireann Skane river  | junk: Wattpad - Stories to obsess over | PDF Site Visit Report - epa.ie [DuckDuckGo] | PDF Site Visit Report - epa.ie [DuckDuckGo] |
| Rufus balenaEtcher supported compressed image formats zst xz | relevant: Rufus - Create bootable USB drives the easy way | Balena Etcher Pro- Request Decompress zstandard compressed images on ... [DuckDu | Balena Etcher Pro- Request Decompress zstandard compressed images on ... [DuckDu |
