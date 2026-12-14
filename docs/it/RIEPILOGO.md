# Riepilogo del progetto: a che punto siamo (14 dicembre 2026, mattina)

Questo file racconta in parole semplici cosa è stato fatto, cosa manca e cosa serve da te. Lo stato ufficiale resta su GitHub (issue e PR) e in `docs/milestones/`. Le righe di M0-5 e M0-7 in `docs/milestones/M0.md` si aggiornano quando viene unita la PR #33.

## In breve
- **M0 (misure di partenza):** quasi finita. Manca una prova valida del codificatore (soak di 30 minuti) e poi la decisione finale (M0-8), che devi approvare tu.
- **M1 (prima versione dell'app):** 8 parti su 16 sono finite, più i pezzi aggiunti dall'1 al 14 dicembre. Il PC manda un'immagine di prova codificata davvero in HEVC e ora regola la qualità in base alla rete; il tablet trova il PC da solo sul Wi-Fi. La cattura dello schermo vero arriva con M1-9. L'app Android non è ancora stata provata sul tablet.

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
| M1-12 (seguito) | la tray chiude la finestra di abbinamento quando si chiude la sua connessione; controllo della tray passato 5 volte su 5 il 13 dicembre | #61 |
| M1-7 (seguito) | regolazione della qualità più robusta: se la rete cade il PC riprova con pause più lunghe, gestisce i silenzi e riprova dopo un abbinamento non riuscito | #62 |
| M1-11 | prova automatica con immagine che si muove e poi si ferma, per misurare i ritardi | #65 |
| M1-15 | installer per il solo utente di Windows (non ancora firmato), avvio automatico e versione di prova su GitHub | #66 |

## Cosa è successo stanotte (1 dicembre)
- **Unite in `main`:** #45 (tray ↔ motore, al terzo giro di revisione: i primi due erano falliti), #47 (informazioni sulla rete dal tablet), #48 e #51 (lista dei PC nell'app), #49 (la tray, l'icona vicino all'orologio) e #50 (il programma che misura i ritardi in automatico, M1-11), entrambe al secondo giro.
- **Bloccata, serve te:** M1-8 (schermo virtuale). Creare e togliere lo schermo virtuale cambia la configurazione degli schermi, e la cartella `C:\VirtualDisplayDriver` oggi può essere modificata da qualsiasi programma: va protetta con un comando da amministratore. I passi sono nella issue #22.
- **Nuova issue #52:** piccoli miglioramenti alla regolazione della qualità trovati in revisione (non urgenti).
- Ogni revisione ha trovato qualcosa di vero (sicurezza dell'abbinamento, test instabili, misure falsate): per questo quasi tutte le PR hanno avuto bisogno di almeno un secondo giro.

**Da fare, senza bisogno di te:** i seguiti scritti nelle issue #26, #52 e #25.

**Da fare, servi tu o il tablet:** M1-8 (schermo virtuale), poi M1-9 (cattura dello schermo vero), M1-10 (tocco e penna), M1-14 (USB), M1-15 (installer e firma), M1-16 (guida finale).

## Cosa serve da te
1. **Prova dell'app sul tablet** (M1-6): GUIDA, sezione 14 bis.
2. **Sessione con te presente per lo schermo virtuale** (M1-8, issue #22): servono permessi da amministratore.
3. **Incollare in ChatGPT** il file `docs/reviews/M1-chatgpt.md` (GUIDA §11).
4. **Decisioni:**
   - porta 47800 per il motore;
   - obiettivo di M1: 2960×1848 a 60 Hz;
   - regola dei test di velocità: ADR-0018 (PR #70, da decidere);
   - ADR-0017: il driver dello schermo virtuale è incluso nel pacchetto ma non installato.
5. **Firma dell'installer** (issue #29).
6. **M0-5:** terza prova e misura valida del codificatore.
7. **Approvazione di M0.**

## Cose imparate per lavorare bene
- I comandi lanciati nel tuo terminale aspettano un tuo clic: vanno avviati prima che tu ti allontani.
- Lo screensaver blocca le prove sullo schermo: va tenuto spento durante le prove.
- Le revisioni hanno trovato problemi veri in quasi ogni parte, soprattutto su sicurezza e ritardi: per questo ogni parte passa da 2 a 4 giri di revisione prima di entrare in `main`.
