# Riepilogo del progetto: a che punto siamo (14 dicembre 2026)

Questo file racconta in parole semplici cosa è stato fatto, cosa manca e cosa serve da te. Lo stato ufficiale resta su GitHub (issue e PR) e in `docs/milestones/`. Le righe di M0-5 e M0-7 in `docs/milestones/M0.md` si aggiornano quando viene unita la PR #33.

## In breve
- **M0 (misure di partenza):** quasi finita. Manca una prova valida del codificatore (soak di 30 minuti) e poi la decisione finale (M0-8), che devi approvare tu.
- **M1 (prima versione dell'app):** 8 parti su 16 sono finite, più i pezzi aggiunti dall'11 al 14 dicembre. Il PC manda un'immagine di prova codificata davvero in HEVC e ora regola la qualità in base alla rete; il tablet trova il PC da solo sul Wi-Fi. La cattura dello schermo vero arriva con M1-9. L'app Android non è ancora stata provata sul tablet.

## M0: cosa sappiamo
| Parte | Stato | Risultato |
|---|---|---|
| M0-1 ambiente di sviluppo | fatto | Rust, Android, FFmpeg con `hevc_qsv` |
| M0-2 repository | fatto | `main` protetto, controlli CI obbligatori (attivati da te) |
| M0-3 controlli sul tablet | fatto | Android 16, tethering USB presente, pannello a 120 Hz |
| M0-4 pagina timer | fatto | `tools/latency-timer.html` |
| M0-5 capacità del codificatore | quasi | PR #33 aperta: numeri buoni, manca il soak valido |
| M0-6 confronto con Apollo + Artemis | fatto | USB p50 33 ms, Wi-Fi p50 50 ms (a ~60 fps) |
| M0-7 USB "attacca e va" (AOA) | fatto | ADR-0016: serve un driver firmato da installare una volta |
| M0-8 decisione go/no-go | da fare | dopo M0-5 |

**Numeri principali di M0-5** (scheda grafica Iris Xe, schermo 2960×1848):
- a 120 fps la scheda non ci arriva: si ferma a circa 60–78 fps, con 9–16 ms per fotogramma;
- a **60 fps regge** (circa 9–11 ms per fotogramma);
- con lo schermo virtuale come principale, lo schermo gira davvero a 121 fps (misura provvisoria); con il portatile come principale gira solo a 61 fps.

**Proposta per M0-8, da decidere insieme:** M1 punta a **2960×1848 a 60 Hz**. I 120 Hz restano un esperimento per dopo.

## M1: cosa è già nel codice
| Parte | Cosa fa | PR |
|---|---|---|
| M1-1 | struttura del progetto e CI (Windows, Linux, Android) | #31 |
| M1-2 | formato dei messaggi PC↔tablet, recupero pacchetti persi (FEC) | #32 |
| M1-3 | connessione QUIC cifrata, solo dispositivi abbinati, codice monouso | #34 |
| M1-4 | motore sul PC con immagine di prova, telemetria | #35, #42 |
| M1-5 | cuore del client sul tablet (Rust, decodifica Android) | #36 |
| M1-6 | app Android: abbinamento, schermata video a 120 Hz | #39 (manca la tua prova sul tablet) |
| M1-7 | codificatore vero (FFmpeg, QSV) e regolazione automatica della qualità | #41 |
| M1-7 (seguito) | il tablet manda al PC le informazioni sulla rete, così la qualità scende e risale da sola; messaggio "PC error" sul tablet | #47 |
| M1-12 parte A | collegamento sicuro tra la tray (l'icona vicino all'orologio) e il motore, tablet abbinati salvati, "scollega" chiude subito lo stream | #45 |
| M1-6 (seguito) | lista dei PC trovati nell'app; l'indirizzo nuovo si salva solo dopo una connessione verificata | #48, #51 |
| M1-13 | PC e tablet si trovano da soli sul Wi-Fi (mDNS) | #38 |
| M1-12 (seguito) | la tray chiude la finestra di abbinamento quando si chiude la sua connessione; tutti e 5 i controlli della tray passati il 13 dicembre | #61 |
| M1-7 (seguito) | regolazione della qualità più robusta: se il PC ha un errore, il tablet si ricollega da solo con pause sempre più lunghe (da 0,5 a 8 secondi); meno cambi di qualità quando il tablet tace; se il tablet non è più abbinato smette subito di riprovare | #62 |
| M1-11 | prova automatica con immagine che si muove e poi si ferma, per misurare i ritardi | #65 |
| M1-15 | installer per il solo utente di Windows (non ancora firmato), avvio automatico; l'installer viene costruito su GitHub a ogni modifica (file scaricabile per 14 giorni, GUIDA 14 ter); per pubblicare servono la release di FFmpeg (fatta da te, GUIDA §13) e la firma; FFmpeg ora è la nostra versione ridotta, solo LGPL, e l'installer passa da 31,8 a 4,5 MB | #66, #81 |

## Cosa è successo dall'11 al 14 dicembre
- **Unite in `main`:** #56 (strumento della CI) e #58 (libreria serde_json, corregge tre avvisi di sicurezza); #64 (controllo di sicurezza `cargo-audit` solo su Linux, perché sul server Windows della CI mancava a volte un programma per aprire gli archivi); #61 (la tray chiude la finestra di abbinamento quando si chiude la sua connessione); #62 (regolazione della qualità più robusta, chiude #52); #65 (prova automatica con immagine che si muove e poi si ferma); #66 (installer per il solo utente, non ancora firmato, con avvio automatico); #69 e #72 (pacchetto di revisione per ChatGPT); #75 (test che fallivano a caso); #73 e #74 (librerie "ritirate" sostituite; ora il controllo le segnala).
- **Revisioni avversarie:** un secondo revisore cerca apposta i difetti. Ha trovato e fatto correggere:
  - in #61 un codice QR che restava valido ma nascosto;
  - in #62 una riconnessione che si arrendeva al primo tentativo, tagli di qualità troppo frequenti e un tablet non più abbinato mostrato come "errore del PC";
  - in #65 un errore al confine tra fase in movimento e fase ferma;
  - in #66 un installer costruito con il compilatore GNU che non partiva, l'elenco delle licenze FFmpeg incompleto (ora segnato sulla issue #67) e i file del driver schermo non ricontrollati.
- **Test che fallivano a caso:** corretti (#75), anche quello del codificatore sulla scheda grafica.
- **Aperta, non ancora unita:** #70 (bozza della regola ADR-0018 sui test di velocità, da decidere alla tua approvazione di M1).

## Cosa è successo il 14 dicembre
- **#79 unita:** test che mancavano (il timer di scadenza, il riavvio con fotogrammi in viaggio, il controllo della qualità sulla scheda grafica). Chiude #78.
- **#81 unita:** FFmpeg ora lo costruiamo noi, ridotto e solo LGPL. L'installer passa da 31,8 a 4,5 MB. Una revisione avversaria ha trovato un problema nei passi di pubblicazione e l'ha fatto correggere. Chiude #67. Per fare una release serve ancora la tua pubblicazione di FFmpeg (GUIDA §13) e la firma (#29).
- **#82 in bozza:** il tablet non si blocca più per un numero di fotogramma sbagliato (#80). Diversi giri di revisione; i due revisori hanno approvato. Serve la misura HIL prima e dopo, con te presente. La regola nuova (ADR-0019) la confermi all'approvazione di M1.
- **#77 aperta:** il tablet scarta fotogrammi completi dopo un blocco, il tempo limite non guarda la dimensione del fotogramma e le tabelle del recupero pacchetti si costruiscono durante lo stream. Tocca la parte più delicata; serve la HIL con te presente, quindi non è iniziata.

**Da fare, senza bisogno di te:** M1-9 (cattura dello schermo, aspetta M1-8) e M1-16 (guida finale).

**Da fare, servi tu o il tablet:** M1-6 (tua prova sul tablet), M1-8 (schermo virtuale, sessione con te presente), M1-10 (tocco e penna sul tablet), M1-11 (prima prova sul dispositivo con te presente, GUIDA §9, dopo la regola ADR-0018), M1-14 (cavo USB, forse un passo una tantum sul profilo di rete), M1-15 (pubblicare la release `ffmpeg-8.1.4-1`, GUIDA §13, e la firma, issue #29).

## Cosa serve da te
1. **Prova dell'app sul tablet** (M1-6): GUIDA, sezione 14 bis.
2. **Sessione con te presente per lo schermo virtuale** (M1-8, issue #22): servono permessi da amministratore.
3. **Prima prova di M1-11 sul dispositivo** (GUIDA §9, con `-Pattern scripted`): tu presente, tablet collegato. Nella stessa sessione, Claude ti darà i comandi per due prove `gpu-bars` per #82 (una su `main`, una sulla PR). #77 si misura quando sarà pronta.
4. **Pubblicare la release `ffmpeg-8.1.4-1`** seguendo GUIDA §13, dopo aver aggiornato la cartella con `main`.
5. **Incollare in ChatGPT** il file `docs/reviews/M1-chatgpt.md` (GUIDA §11).
6. **Decisioni:**
   - porta 47800 per il motore;
   - obiettivo di M1: 2960×1848 a 60 Hz;
   - regola dei test di velocità: ADR-0018 (PR #70, da decidere; consiglio: opzione 2);
   - ADR-0019 (PR #82): il numero dei fotogrammi non riparte mai dentro uno stream — da confermare all'approvazione;
   - ADR-0017 (già scritta: il driver è nel pacchetto ma non installato) — da confermare all'approvazione;
   - chiudere #20 (M1-6) solo dopo la tua prova sul tablet, invece di aspettare altro lavoro (consiglio: sì).
7. **Firma dell'installer** (issue #29).
8. **M0-5:** terza prova e misura valida del codificatore.
9. **Approvazione di M0.**

## Cose imparate per lavorare bene
- I comandi lanciati nel tuo terminale aspettano un tuo clic: vanno avviati prima che tu ti allontani.
- Lo screensaver blocca le prove sullo schermo: va tenuto spento durante le prove.
- Le revisioni hanno trovato problemi veri in quasi ogni parte, soprattutto su sicurezza e ritardi: per questo ogni parte passa da 2 a 4 giri di revisione prima di entrare in `main`.
- Le revisioni avversarie (un secondo revisore che cerca apposta i difetti) hanno trovato almeno un problema in ogni PR delicata.
