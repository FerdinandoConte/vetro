# Riepilogo del progetto: a che punto siamo (19 dicembre 2026)

Questo file racconta in parole semplici cosa è stato fatto, cosa manca e cosa serve da te. Lo stato ufficiale resta su GitHub (issue e PR) e in `docs/milestones/`. Le righe di M0-5 e M0-7 in `docs/milestones/M0.md` si aggiornano quando viene unita la PR #33.

## In breve
- **M0 (misure di partenza):** quasi finita. Manca una prova valida del codificatore (soak di 30 minuti) e poi la decisione finale (M0-8), che devi approvare tu.
- **M1 (prima versione dell'app):** 8 parti su 16 sono finite, più i pezzi aggiunti dall'11 al 19 dicembre. Il PC manda un'immagine di prova codificata davvero in HEVC e regola la qualità in base alla rete; il tablet trova il PC da solo sul Wi-Fi. **Dal 19 dicembre l'app Android è stata provata sul tuo tablet**: le barre di prova si vedono a 120 Hz. La cattura dello schermo vero arriva con M1-9, dopo lo schermo virtuale (M1-8).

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
| M1-6 | app Android: abbinamento, schermata video a 120 Hz | #39, #85, #92 (provata sul tablet il 19 dicembre; M1-6 resta aperta, vedi sotto) |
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
- **Aperta, non ancora unita:** #70 (regola ADR-0018 sui test di velocità; accettata il 19 dicembre, vedi sotto).

## Cosa è successo il 14 dicembre
- **#79 unita:** test che mancavano (il timer di scadenza, il riavvio con fotogrammi in viaggio, il controllo della qualità sulla scheda grafica). Chiude #78.
- **#81 unita:** FFmpeg ora lo costruiamo noi, ridotto e solo LGPL. L'installer passa da 31,8 a 4,5 MB. Una revisione avversaria ha trovato un problema nei passi di pubblicazione e l'ha fatto correggere. Chiude #67. Per fare una release serve ancora la tua pubblicazione di FFmpeg (GUIDA §13) e la firma (#29).
- **#82 in bozza:** il tablet non si blocca più per un numero di fotogramma sbagliato (#80). Diversi giri di revisione; i due revisori hanno approvato. Serve la misura HIL prima e dopo, con te presente. La regola nuova (ADR-0019) la confermi all'approvazione di M1.
- **#77 aperta:** il tablet scarta fotogrammi completi dopo un blocco, il tempo limite non guarda la dimensione del fotogramma e le tabelle del recupero pacchetti si costruiscono durante lo stream. Tocca la parte più delicata; serve la HIL con te presente, quindi non è iniziata.

## Cosa è successo dal 15 al 19 dicembre
- **Prima immagine sul tuo tablet (19 dicembre):** con l'hotspot del telefono le barre di prova (`gpu-bars`, 2960×1848) sono andate per 5 minuti a 119 fotogrammi al secondo, schermo a 120 Hz, e l'uscita è immediata. Per arrivarci sono servite due correzioni, unite in `main`:
  - #85: l'app si chiudeva da sola premendo Pair;
  - #92: l'immagine si bloccava al primo fotogramma (chiude #91).
- **Primi numeri sul dispositivo** (hotspot, tu al computer: sono rumorosi e **non** sono la base di confronto): codifica di solito circa 5,4 ms, rete circa 5,1 ms (60,7 ms nel caso peggiore su 100), decodifica circa 7,1 ms. Il tempo di visualizzazione non si misura ancora (#93), quindi manca il totale.
- **M1-6 resta aperta**, non chiusa: la prova sul tablet è passata, ma nella issue #20 mancano ancora il Gradle wrapper e l'ABI x86_64. Seguiti già aperti: #86 (immagine allungata se la finestra non è orizzontale), #87 (permesso di rete locale di Android 17), #93 (tempo di visualizzazione nella telemetria).
- **Schermo virtuale (M1-8, PR #84 ancora in bozza):** la fase 1 è approvata da entrambi i revisori (versione fd76848; me l'hanno riferito, le revisioni non sono su GitHub). Alla prima prova con te presente Windows aveva salvato da solo la disposizione degli schermi estesi, cosa che il progetto non prevedeva, e il progetto è stato rivisto. Il 19 dicembre, partendo da "Duplica", tre prove sono andate tutte bene: il controllo che non cambia nulla, la creazione e rimozione dello schermo virtuale una volta, e la sequenza completa (creare, togliere, cambiare frequenza, rimettere com'era). Creare lo schermo virtuale richiede 81-141 ms, toglierlo 32-177 ms, cambiare modalità 25-64 ms, rimettere tutto come prima circa 1 s. Lo schermo duplicato è tornato esattamente com'era.
  - **Mancano, e le chiedono i criteri di M1-8:** la prova con lo schermo virtuale come schermo principale (per vedere se Windows disegna a 120 al secondo) e il via libera del revisore, che comprende la revisione del progetto rivisto.
  - **Elencate ma non ancora decise:** la prova con riavvio (spegnere il motore di colpo e riaccenderlo), il motore che usa davvero lo schermo virtuale con il tablet (oggi parte ancora senza), il passo da amministratore che sistema la cartella delle impostazioni del driver, e la tua conferma di ADR-0021.
  - **ADR-0021 in una riga:** lo schermo virtuale si accende e si spegne con le impostazioni schermo di Windows, non con i comandi del driver.
  - Fino ad allora il motore resta senza schermo virtuale. Seguito #88: un codice di chiusura per i problemi del PC che riprovare non risolve.
- **ADR-0018 accettata (PR #70):** hai scelto l'opzione 2 il 19 dicembre. Limite fisso 40/80 ms, base di confronto da 5 prove, una ripetizione prima di dichiarare un peggioramento. Prima di misurare la base serve ancora il contatore dei dati persi nel file delle misure.
- **#82 (ADR-0019):** approvata dai revisori, aspetta le due prove `gpu-bars` (prima e dopo) con te presente.

**Da fare, senza bisogno di te:** il contatore dei dati persi e il tempo di visualizzazione (#93), la revisione del progetto rivisto di M1-8, M1-9 (cattura dello schermo, aspetta M1-8) e M1-16 (guida finale).

**Da fare più avanti:** la fase dedicata alla grafica e all'esperienza d'uso della tray e dell'app Android (issue #71).

**Da fare, servi tu o il tablet:** M1-8 (la prova con lo schermo virtuale come principale, la prova con riavvio, il motore che usa davvero lo schermo virtuale e il passo da amministratore), M1-6 (controllo sul tablet di #86: l'immagine non deve essere allungata con la finestra non orizzontale), M1-10 (tocco e penna), M1-11 (misure sul Wi-Fi di casa), M1-14 (cavo USB, forse un passo una tantum sul profilo di rete), M1-15 (pubblicare la release `ffmpeg-8.1.4-1` e la firma, issue #29).

## Cosa serve da te
La prova sul tablet e la decisione su ADR-0018 sono fatte: non servono più. (Resta il controllo di #86, vedi sopra.)

1. **Misure sul Wi-Fi di casa** (M1-11, GUIDA §9): solo dopo #93 e il contatore dei dati persi, con te presente e il tablet collegato. Nella stessa sessione, Claude ti darà i comandi per le due prove `gpu-bars` di #82 (una su `main`, una sulla PR). #77 si misura quando sarà pronta.
2. **Prossimi passi dello schermo virtuale** (M1-8, issue #22): Claude ti chiederà un'altra sessione con te presente e ti darà i comandi. Serviranno: la prova con lo schermo virtuale come schermo principale, la prova con riavvio, il motore che usa davvero lo schermo virtuale con il tablet, e il passo con i permessi da amministratore (lo esegui tu). Poi dovrai confermare ADR-0021 (lo schermo virtuale si accende e si spegne con le impostazioni schermo di Windows, non con i comandi del driver).
3. **Pubblicare la release `ffmpeg-8.1.4-1`** seguendo GUIDA §13, dopo aver aggiornato la cartella con `main`.
4. **Incollare in ChatGPT** il file `docs/reviews/M1-chatgpt.md` (GUIDA §11).
5. **Firma dell'installer** (issue #29).
6. **M0-5:** terza prova e misura valida del codificatore. Poi **approvazione di M0**.
7. **Conferme che restano** (all'approvazione di M1):
   - ADR-0017 (il driver è nel pacchetto ma non installato);
   - ADR-0019 (PR #82): il numero dei fotogrammi non riparte mai dentro uno stream;
   - porta 47800 per il motore;
   - obiettivo di M1: 2960×1848 a 60 Hz.
8. **Decisione da prendere:** chiudere #20 (M1-6) adesso e spostare il Gradle wrapper e l'ABI x86_64 in una nuova issue? Consiglio: sì, così M1-6 non resta aperta per due lavori di costruzione.

## Cose imparate per lavorare bene
- I comandi lanciati nel tuo terminale aspettano un tuo clic: vanno avviati prima che tu ti allontani.
- Lo screensaver blocca le prove sullo schermo: va tenuto spento durante le prove.
- Le revisioni hanno trovato problemi veri in quasi ogni parte, soprattutto su sicurezza e ritardi: per questo ogni parte passa da 2 a 4 giri di revisione prima di entrare in `main`.
- Le revisioni avversarie (un secondo revisore che cerca apposta i difetti) hanno trovato almeno un problema in ogni PR delicata.
