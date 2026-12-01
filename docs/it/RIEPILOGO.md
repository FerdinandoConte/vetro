# Riepilogo del progetto: a che punto siamo (1 dicembre 2026)

Questo file racconta in parole semplici cosa è stato fatto, cosa manca e cosa serve da te. Lo stato ufficiale resta su GitHub (issue e PR) e in `docs/milestones/`. Le righe di M0-5 e M0-7 in `docs/milestones/M0.md` si aggiornano quando viene unita la PR #33.

## In breve
- **M0 (misure di partenza):** quasi finita. Manca una prova valida del codificatore (soak di 30 minuti) e poi la decisione finale (M0-8), che devi approvare tu.
- **M1 (prima versione dell'app):** 7 parti su 16 sono finite e unite in `main`. Il PC sa già mandare un'immagine di prova (barre colorate) codificata davvero in HEVC; la cattura dello schermo vero arriva con M1-9. L'app Android esiste ma non è ancora stata provata sul tablet.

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
| M1-13 | PC e tablet si trovano da soli sul Wi-Fi (mDNS) | #38 |

**In corso:** M1-12 parte A, cioè il collegamento sicuro tra la tray e il motore e il salvataggio dei tablet abbinati (PR #45). L'ultima correzione chiesta dalla revisione è scritta solo a metà: va finita, provata e rivista una terza volta.

**Da fare, senza bisogno di te:**
- M1-12 parte B, la tray (l'icona vicino all'orologio);
- #44, il tablet che manda al PC le informazioni sulla rete;
- #43, la lista dei PC trovati dentro l'app;
- M1-11, il programma che misura i ritardi in automatico (scrivere il codice);
- M1-8, il controllo dello schermo virtuale (se si può fare senza permessi da amministratore).

**Da fare, servi tu o il tablet:** M1-9 (cattura dello schermo vero, dopo M1-8), M1-10 (tocco e penna), M1-14 (USB), M1-15 (installer e firma), M1-16 (guida finale).

## Cosa serve da te (quando hai tempo)
1. **Terzo giro di prove M0-5** (circa 80 minuti a PC fermo, con caricatore e screensaver spento). Lo script è salvato nella issue #6; Claude te lo lancia nel terminale mentre sei presente, poi tu lasci il PC.
2. **Prova dell'app sul tablet** (M1-6): i passi sono nella GUIDA, sezione 14 bis. Prima imposta il Wi-Fi di casa come rete **Privata**: ora è Pubblica e il tablet non troverebbe il PC.
3. **Misure "pulite" del codificatore**: vanno fatte con il caricatore collegato, come il punto 1. Si possono fare nella stessa sessione.
4. **Decisioni brevi:**
   - porta fissa 47800 per il motore (consiglio: sì);
   - per M1-6, nella prova sul tablet puoi già vedere le barre colorate avviando il motore con `--test-pattern gpu-bars`;
   - M0-8: puntare a 60 Hz (consiglio: sì).
5. **Approvazione finale di M0**, dopo M0-8.

## Cose imparate per lavorare bene
- I comandi lanciati nel tuo terminale aspettano un tuo clic: vanno avviati prima che tu ti allontani.
- Lo screensaver blocca le prove sullo schermo: va tenuto spento durante le prove.
- Le revisioni hanno trovato problemi veri in quasi ogni parte, soprattutto su sicurezza e ritardi: per questo ogni parte passa da 2 a 4 giri di revisione prima di entrare in `main`.
