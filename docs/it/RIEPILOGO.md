# Riepilogo del progetto: a che punto siamo (1 dicembre 2026, mattina)

Questo file racconta in parole semplici cosa è stato fatto, cosa manca e cosa serve da te. Lo stato ufficiale resta su GitHub (issue e PR) e in `docs/milestones/`. Le righe di M0-5 e M0-7 in `docs/milestones/M0.md` si aggiornano quando viene unita la PR #33.

## In breve
- **M0 (misure di partenza):** quasi finita. Manca una prova valida del codificatore (soak di 30 minuti) e poi la decisione finale (M0-8), che devi approvare tu.
- **M1 (prima versione dell'app):** 7 parti su 16 sono finite, più i pezzi aggiunti stanotte (vedi sotto). Il PC manda un'immagine di prova codificata davvero in HEVC e ora regola la qualità in base alla rete; il tablet trova il PC da solo sul Wi-Fi. La cattura dello schermo vero arriva con M1-9. L'app Android non è ancora stata provata sul tablet.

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

## Cosa è successo stanotte (1 dicembre)
- **Unite in `main`:** #45 (tray ↔ motore, al terzo giro di revisione: i primi due erano falliti), #47 (informazioni sulla rete dal tablet), #48 e #51 (lista dei PC nell'app), #49 (la tray, l'icona vicino all'orologio) e #50 (il programma che misura i ritardi in automatico, M1-11), entrambe al secondo giro.
- **Bloccata, serve te:** M1-8 (schermo virtuale). Creare e togliere lo schermo virtuale cambia la configurazione degli schermi, e la cartella `C:\VirtualDisplayDriver` oggi può essere modificata da qualsiasi programma: va protetta con un comando da amministratore. I passi sono nella issue #22.
- **Nuova issue #52:** piccoli miglioramenti alla regolazione della qualità trovati in revisione (non urgenti).
- Ogni revisione ha trovato qualcosa di vero (sicurezza dell'abbinamento, test instabili, misure falsate): per questo quasi tutte le PR hanno avuto bisogno di almeno un secondo giro.

**Da fare, senza bisogno di te:** i seguiti scritti nelle issue #26, #52 e #25.

**Da fare, servi tu o il tablet:** M1-8 (schermo virtuale), poi M1-9 (cattura dello schermo vero), M1-10 (tocco e penna), M1-14 (USB), M1-15 (installer e firma), M1-16 (guida finale).

## Cosa serve da te (quando hai tempo)
1. **Terzo giro di prove M0-5 e misure "pulite" del codificatore** (circa 80 minuti a PC fermo, con caricatore e screensaver spento). Lo script è nella issue #6: Claude te lo lancia nel terminale mentre sei presente, poi tu lasci il PC.
2. **Prova dell'app sul tablet** (M1-6): GUIDA, sezione 14 bis, passi 1–8 (il passo 8 è nuovo: la lista dei PC). Prima imposta il Wi-Fi di casa come rete **Privata**: ora è Pubblica e il tablet non troverebbe il PC.
3. **Schermo virtuale** (M1-8): una sessione con te presente, circa 30 minuti: un comando da amministratore per proteggere la cartella e qualche cambio di schermo da guardare. Passi nella issue #22.
4. **Decisioni brevi:**
   - porta fissa 47800 per il motore (consiglio: sì);
   - chiudere #20 (M1-6) solo dopo la tua prova sul tablet, invece di aspettare altro lavoro (consiglio: sì);
   - M0-8: puntare a 2960×1848 a 60 Hz (consiglio: sì);
   - più avanti, prima delle prime misure di riferimento: una regola nuova per decidere quando un peggioramento è "troppo" (una nuova decisione scritta, cioè un ADR; issue #25).
5. **Approvazione finale di M0**, dopo M0-8.
6. **Prova della tray:** `powershell -NoProfile -ExecutionPolicy Bypass -File tools\run-tray.ps1`, da una finestra PowerShell aperta nella cartella del progetto (la prima volta compila per qualche minuto); controlla l'icona, il QR e "Confirm unpair".
7. Facoltativo: `cargo install cargo-deny --locked` per avere anche sul portatile il controllo delle licenze e delle librerie con problemi noti, che oggi gira solo su GitHub.

## Cose imparate per lavorare bene
- I comandi lanciati nel tuo terminale aspettano un tuo clic: vanno avviati prima che tu ti allontani.
- Lo screensaver blocca le prove sullo schermo: va tenuto spento durante le prove.
- Le revisioni hanno trovato problemi veri in quasi ogni parte, soprattutto su sicurezza e ritardi: per questo ogni parte passa da 2 a 4 giri di revisione prima di entrare in `main`.
