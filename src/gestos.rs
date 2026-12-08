//! Reconocimiento de gestos sobre los eventos ya grabados.
//!
//! Entrada: los `RecordedEvent` de una sesión (o el `session_events.json` de una
//! sesión anterior). Salida: `acciones_detectadas.json` en la misma carpeta, con
//! los gestos reconocidos, su ventana temporal y la región de pantalla que
//! abarcan.
//!
//! Son **hechos geométricos, no intenciones**: un «círculo» puede ser rodear
//! algo o girar sobre un mapa, y un «clic» puede ser pulsar un botón o señalar
//! un texto. La intención la pondrá la capa que interprete la
//! transcripción del micro; aquí solo se describe lo que hizo el ratón.
//!
//! Todo es geometría sobre las coordenadas absolutas del escritorio, así que el
//! análisis es idéntico en Linux, Windows y macOS.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::model::{RecordedEvent, round2};

/// Fichero de acciones dentro de la carpeta de la sesión.
pub const ARCHIVO: &str = "acciones_detectadas.json";
/// Versión del esquema de `acciones_detectadas.json`.
pub const VERSION: u32 = 1;

const TAU: f64 = std::f64::consts::TAU;
/// Margen alrededor de un trazo para que la región incluya el objeto señalado.
const MARGEN_REGION_PX: f64 = 12.0;
/// Carpeta, dentro de la sesión, con la miniatura de cada acción.
pub const CARPETA_RECORTES: &str = "acciones";
/// El recorte es un poco más grande que la región: un 15 % del lado menor, con
/// un mínimo y un máximo en píxeles para que el objeto señalado se vea entero.
const MARGEN_RECORTE_RELATIVO: f64 = 0.15;
const MARGEN_RECORTE_MINIMO_PX: f64 = 12.0;
const MARGEN_RECORTE_MAXIMO_PX: f64 = 160.0;

/// Umbrales del análisis. Se escriben en el JSON para que el resultado sea
/// reproducible: con los mismos eventos y umbrales sale el mismo fichero.
#[derive(Debug, Clone, Serialize)]
pub struct Umbrales {
    /// Silencio de movimiento que cierra un trazo (una pausa más larga separa
    /// un gesto del siguiente, aunque el puntero no se haya parado del todo).
    pub pausa_ms: u64,
    /// Tamaño de la región que se asocia a un clic.
    pub radio_objetivo_px: f64,
    /// Paso del remuestreo del trazo por distancia.
    pub paso_muestreo_px: f64,
    /// Amplitud mínima de un vaivén para contarlo como reversión.
    pub reversion_amplitud_px: f64,
    /// Fracción del eje que debe recorrer un vaivén; crece con el tamaño del
    /// gesto para que el temblor de la mano no cuente como reversión.
    pub reversion_amplitud_relativa: f64,
    /// Cuántas veces un vaivén tiene que medir el tramo del principio o del final
    /// del trazo para no considerarlo parte del gesto: es el traslado hasta el
    /// sitio donde se dibuja (o la salida después), no el gesto.
    pub traslado_relativo: f64,
    /// Reversiones mínimas para reconocer un zigzag.
    pub reversiones_zigzag: u32,
    /// Cuántas veces debe superar un eje al otro para decidir la orientación.
    pub dominancia_eje: f64,
    /// Lado mayor mínimo del vaivén.
    pub zigzag_lado_minimo_px: f64,
    /// Vueltas mínimas para reconocer un círculo.
    pub vueltas_circulo: f64,
    /// Relación máxima entre el radio mayor y el medio de un círculo.
    pub radio_consistencia: f64,
    /// Cuadratura mínima de la caja de un círculo (lado corto / lado largo).
    pub circulo_cuadratura: f64,
    /// Cierre máximo (distancia fin-inicio / radio medio) de un círculo.
    pub circulo_cierre: f64,
    /// Fracción del giro que debe ir en el mismo sentido para ser un círculo:
    /// un vaivén acumula giro a favor y en contra aunque la suma dé una vuelta.
    pub giro_consistente: f64,
    /// Duración mínima de un círculo (acción completa, repeticiones incluidas):
    /// un giro así exige tiempo; menos es un vaivén o un temblor.
    pub circulo_duracion_ms: u64,
    /// Pulsación máxima de un clic: mantener el botón más tiempo no es un clic.
    pub clic_max_ms: u64,
    /// Ventana máxima entre dos clics para considerarlos doble clic.
    pub doble_clic_ms: u64,
    /// Separación máxima entre dos clics de un doble clic.
    pub doble_clic_distancia_px: f64,
    /// Recorrido mínimo para intentar reconocer una forma.
    pub recorrido_minimo_px: f64,
}

impl Default for Umbrales {
    fn default() -> Self {
        Self {
            pausa_ms: 300,
            radio_objetivo_px: 48.0,
            paso_muestreo_px: 8.0,
            reversion_amplitud_px: 12.0,
            reversion_amplitud_relativa: 0.10,
            traslado_relativo: 2.0,
            reversiones_zigzag: 3,
            dominancia_eje: 1.5,
            zigzag_lado_minimo_px: 60.0,
            vueltas_circulo: 0.9,
            radio_consistencia: 1.8,
            circulo_cuadratura: 0.5,
            circulo_cierre: 0.25,
            giro_consistente: 0.75,
            circulo_duracion_ms: 800,
            clic_max_ms: 500,
            doble_clic_ms: 400,
            doble_clic_distancia_px: 8.0,
            recorrido_minimo_px: 40.0,
        }
    }
}

/// Gestos reconocidos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TipoAccion {
    Circulo,
    Zigzag,
    Clic,
    DobleClic,
    Arrastre,
}

impl TipoAccion {
    /// Nombre legible para terminal e interfaz.
    pub fn etiqueta(self) -> &'static str {
        match self {
            Self::Circulo => "círculo",
            Self::Zigzag => "zigzag",
            Self::Clic => "clic",
            Self::DobleClic => "doble clic",
            Self::Arrastre => "arrastre",
        }
    }
}

/// Sentido dominante de un zigzag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Orientacion {
    Horizontal,
    Vertical,
}

/// Rectángulo afectado por la acción, en coordenadas del escritorio virtual.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Region {
    pub x: f64,
    pub y: f64,
    pub ancho: f64,
    pub alto: f64,
}

/// Medidas que justifican la clasificación; sirven para revisar umbrales.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Pistas {
    /// Puntos de movimiento que forman la acción.
    pub puntos: usize,
    pub duracion_ms: u64,
    pub recorrido_px: f64,
    /// Vaivenes a lo ancho (izquierda-derecha-izquierda…).
    pub reversiones_x: u32,
    /// Vaivenes a lo alto (arriba-abajo-arriba…).
    pub reversiones_y: u32,
    /// Vueltas completas (1.0 = una vuelta entera).
    pub vueltas: f64,
    /// Fracción del giro que va en el mismo sentido (1.0 = siempre el mismo).
    pub consistencia_giro: f64,
    /// Distancia entre el final y el inicio, relativa al radio medio.
    pub cierre_relativo: f64,
}

/// Una acción detectada.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Accion {
    pub id: u32,
    pub tipo: TipoAccion,
    pub inicio_ms: u64,
    pub fin_ms: u64,
    pub duracion_ms: u64,
    pub region: Region,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boton: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientacion: Option<Orientacion>,
    /// Nombre de la pantalla que contiene la región, si se conoce el layout.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pantalla: Option<String>,
    pub confianza: f64,
    pub pistas: Pistas,
    /// Miniatura del instante de la acción, relativa a la carpeta de la sesión
    /// (p. ej. «acciones/3.png»). Se recorta del MP4 de la sesión.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorte: Option<String>,
    /// Veces que se repitió el gesto en el mismo sitio (un círculo repasado).
    /// Solo se serializa cuando hay repetición: 1 es el valor de un gesto suelto.
    #[serde(skip_serializing_if = "es_una_repeticion")]
    pub repeticiones: u32,
}

fn es_una_repeticion(repeticiones: &u32) -> bool {
    *repeticiones <= 1
}

/// Pantalla con su geometría, para situar cada acción.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pantalla {
    pub nombre: String,
    pub x: f64,
    pub y: f64,
    pub ancho: f64,
    pub alto: f64,
}

/// Pantallas del escritorio actual (Linux y Windows); vacío si la plataforma
/// no expone el layout (macOS), en cuyo caso los recortes parten de (0, 0).
pub fn pantallas_actuales() -> Vec<Pantalla> {
    crate::diagnostics::detect_monitor_layout()
        .geometrias
        .into_iter()
        .map(|monitor| Pantalla {
            nombre: monitor.nombre,
            x: monitor.x,
            y: monitor.y,
            ancho: monitor.ancho,
            alto: monitor.alto,
        })
        .collect()
}

/// Punto del recorrido del puntero con su instante en la sesión.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Punto {
    t: u64,
    x: f64,
    y: f64,
}

impl Punto {
    fn distancia(self, otro: Punto) -> f64 {
        (self.x - otro.x).hypot(self.y - otro.y)
    }
}

/// Pulsación completa de un botón (desde `mouse_down` hasta `mouse_up`).
#[derive(Debug, Clone, PartialEq)]
struct Pulsacion {
    boton: String,
    inicio: u64,
    fin: u64,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl Pulsacion {
    fn duracion(&self) -> u64 {
        self.fin.saturating_sub(self.inicio)
    }

    fn distancia(&self) -> f64 {
        (self.x1 - self.x0).hypot(self.y1 - self.y0)
    }
}

/// Material de entrada del análisis, ya independiente del backend de captura.
#[derive(Debug, Default)]
struct Huella {
    puntos: Vec<Punto>,
    pulsaciones: Vec<Pulsacion>,
    /// Instantes que interrumpen un trazo (pulsaciones de botón y teclas).
    cortes: Vec<u64>,
}

impl Huella {
    fn desde_eventos(eventos: &[RecordedEvent]) -> Self {
        let mut huella = Self::default();
        let mut pulsados: Vec<(String, u64, f64, f64)> = Vec::new();
        for evento in eventos {
            match evento {
                RecordedEvent::MouseMove {
                    timestamp_ms,
                    x,
                    y,
                } => huella.puntos.push(Punto {
                    t: *timestamp_ms,
                    x: *x,
                    y: *y,
                }),
                RecordedEvent::MouseDown {
                    timestamp_ms,
                    x,
                    y,
                    button,
                } => {
                    huella.cortes.push(*timestamp_ms);
                    pulsados.push((button.to_string(), *timestamp_ms, *x, *y));
                }
                RecordedEvent::MouseUp {
                    timestamp_ms,
                    x,
                    y,
                    button,
                    ..
                } => {
                    huella.cortes.push(*timestamp_ms);
                    let nombre = button.to_string();
                    if let Some(indice) = pulsados.iter().rposition(|(boton, ..)| *boton == nombre) {
                        let (boton, inicio, x0, y0) = pulsados.remove(indice);
                        huella.pulsaciones.push(Pulsacion {
                            boton,
                            inicio,
                            fin: *timestamp_ms,
                            x0,
                            y0,
                            x1: *x,
                            y1: *y,
                        });
                    }
                }
                RecordedEvent::KeyPress { timestamp_ms, .. }
                | RecordedEvent::Wheel { timestamp_ms, .. } => huella.cortes.push(*timestamp_ms),
                RecordedEvent::Drag { .. } => {}
            }
        }
        huella.pulsaciones.sort_by_key(|pulsacion| pulsacion.inicio);
        huella.cortes.sort_unstable();
        huella
    }

    /// Trazos de movimiento: se cortan en los silencios largos y en las
    /// pulsaciones (un clic o una tecla interrumpe el gesto anterior).
    fn trazos(&self, umbrales: &Umbrales) -> Vec<Vec<Punto>> {
        let mut salida = Vec::new();
        let mut actual: Vec<Punto> = Vec::new();
        for &punto in &self.puntos {
            let corta = actual.last().is_some_and(|ultimo| {
                punto.t.saturating_sub(ultimo.t) > umbrales.pausa_ms
                    || self
                        .cortes
                        .iter()
                        .any(|corte| *corte > ultimo.t && *corte <= punto.t)
            });
            if corta {
                salida.push(std::mem::take(&mut actual));
            }
            actual.push(punto);
        }
        if !actual.is_empty() {
            salida.push(actual);
        }
        salida
    }
}

/// Caja envolvente de un conjunto de puntos.
#[derive(Debug, Clone, Copy)]
struct Caja {
    x: f64,
    y: f64,
    ancho: f64,
    alto: f64,
}

impl Caja {
    fn desde_puntos(puntos: &[Punto]) -> Self {
        let min_x = puntos.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
        let max_x = puntos.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
        let min_y = puntos.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
        let max_y = puntos.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max);
        Self {
            x: min_x,
            y: min_y,
            ancho: max_x - min_x,
            alto: max_y - min_y,
        }
    }

    fn desde_esquinas(a: (f64, f64), b: (f64, f64)) -> Self {
        Self {
            x: a.0.min(b.0),
            y: a.1.min(b.1),
            ancho: (a.0 - b.0).abs(),
            alto: (a.1 - b.1).abs(),
        }
    }

    fn centrada(centro: (f64, f64), lado: f64) -> Self {
        Self {
            x: centro.0 - lado / 2.0,
            y: centro.1 - lado / 2.0,
            ancho: lado,
            alto: lado,
        }
    }

    fn expandida(self, margen: f64) -> Region {
        Region {
            x: round2(self.x - margen),
            y: round2(self.y - margen),
            ancho: round2(self.ancho + margen * 2.0),
            alto: round2(self.alto + margen * 2.0),
        }
    }
}

/// Analiza los eventos de una sesión y devuelve las acciones reconocidas con
/// las pantallas indicadas como referencia.
pub fn detectar(
    eventos: &[RecordedEvent],
    pantallas: &[Pantalla],
    umbrales: &Umbrales,
) -> Vec<Accion> {
    let huella = Huella::desde_eventos(eventos);
    let mut acciones = detectar_huella(&huella, umbrales);
    situar_en_pantallas(&mut acciones, pantallas);
    acciones
}

fn detectar_huella(huella: &Huella, umbrales: &Umbrales) -> Vec<Accion> {
    let mut acciones: Vec<Accion> = Vec::new();

    // Formas descritas con el puntero (con o sin botón pulsado). Un trazo con
    // varias vueltas encadena varios círculos: son varias acciones.
    for trazo in huella.trazos(umbrales) {
        acciones.extend(clasificar_forma(&trazo, umbrales));
    }

    // Clics y arrastres, salvo los que ya forman parte de una forma.
    acciones.extend(acciones_de_pulsaciones(huella, &acciones, umbrales));

    acciones.sort_by_key(|accion| (accion.inicio_ms, accion.fin_ms));
    // Repasar el mismo círculo no son acciones distintas: es una repetida.
    let mut acciones = fusionar_circulos_repetidos(acciones);
    // Un círculo exige tiempo: lo que dura menos es un vaivén o un temblor. Se
    // mide sobre la acción ya fusionada, porque las repeticiones suman tiempo.
    acciones.retain(|accion| {
        accion.tipo != TipoAccion::Circulo || accion.duracion_ms > umbrales.circulo_duracion_ms
    });
    for (indice, accion) in acciones.iter_mut().enumerate() {
        accion.id = indice as u32 + 1;
    }
    acciones
}

/// Tope de extensión de un gesto repetido, en múltiplos del tamaño de una vuelta:
/// el conjunto de vueltas no puede ocupar mucho más que una vuelta, o el repaso
/// se fue a otra parte de la pantalla y son acciones distintas.
const EXTENSION_MAXIMA_REPETICIONES: f64 = 3.0;

/// Fusiona círculos consecutivos dibujados en el mismo sitio: el gesto repetido
/// cuenta como una acción con `repeticiones`. Cada vuelta se compara con la
/// anterior (repasar es volver a pasar al lado) y la extensión total está
/// acotada, así que un repaso que se desplaza poco a poco sigue siendo la misma
/// acción pero dos sitios distintos no se acaban uniendo. La región de la acción
/// fusionada es la unión de sus vueltas: es la zona que hay que mirar y recortar.
fn fusionar_circulos_repetidos(acciones: Vec<Accion>) -> Vec<Accion> {
    let mut salida: Vec<Accion> = Vec::with_capacity(acciones.len());
    let mut vuelta_anterior: Option<Region> = None;
    for accion in acciones {
        if accion.tipo == TipoAccion::Circulo
            && let Some(ultima) = salida.last_mut()
            && ultima.tipo == TipoAccion::Circulo
            && vuelta_anterior.is_some_and(|vuelta| {
                misma_zona(&vuelta, &accion.region)
                    && extension_razonable(&ultima.region, &accion.region)
            })
        {
            ultima.repeticiones = ultima.repeticiones.saturating_add(accion.repeticiones);
            ultima.fin_ms = ultima.fin_ms.max(accion.fin_ms);
            ultima.duracion_ms = ultima.fin_ms.saturating_sub(ultima.inicio_ms);
            ultima.confianza = ultima.confianza.max(accion.confianza);
            ultima.region = union(&ultima.region, &accion.region);
            vuelta_anterior = Some(accion.region);
            continue;
        }
        vuelta_anterior = (accion.tipo == TipoAccion::Circulo).then_some(accion.region);
        salida.push(accion);
    }
    salida
}

/// Rectángulo que contiene a los dos.
fn union(a: &Region, b: &Region) -> Region {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    let derecha = (a.x + a.ancho).max(b.x + b.ancho);
    let abajo = (a.y + a.alto).max(b.y + b.alto);
    Region {
        x: round2(x),
        y: round2(y),
        ancho: round2(derecha - x),
        alto: round2(abajo - y),
    }
}

/// ¿El conjunto de vueltas sigue siendo del tamaño de un gesto? Se mide contra
/// el lado **mayor** de la vuelta nueva: si la zona acumulada ocupa más de
/// `EXTENSION_MAXIMA_REPETICIONES` veces ese lado, el repaso se desplazó a otro
/// sitio. Con el lado menor no servía: un círculo dibujado a mano sale más ancho
/// que alto, así que el ancho acumulado superaba el tope en cuanto la mano
/// derivaba unos píxeles por vuelta, y un repaso largo se partía en dos acciones.
fn extension_razonable(acumulada: &Region, nueva: &Region) -> bool {
    let lado = nueva.ancho.max(nueva.alto);
    if lado < 1.0 {
        return false;
    }
    let zona = union(acumulada, nueva);
    zona.ancho.max(zona.alto) <= EXTENSION_MAXIMA_REPETICIONES * lado
}

/// ¿Las dos regiones describen el mismo círculo repasado? Dos criterios: los
/// círculos tienen que **solaparse** (centros más cerca que la suma de radios,
/// que es lo que hace la mano al repetir el gesto en el mismo sitio) y ser de
/// tamaño parecido (uno el doble que otro es otro gesto, no una repetición).
fn misma_zona(region: &Region, otra: &Region) -> bool {
    let lado = region.ancho.min(region.alto);
    let otro_lado = otra.ancho.min(otra.alto);
    if lado < 2.0 || otro_lado < 2.0 {
        return false;
    }
    if lado.min(otro_lado) / lado.max(otro_lado) < 0.5 {
        return false;
    }
    // Margen del 15 % del lado mayor: al repasar, la mano no deja los dos
    // círculos exactamente en el mismo sitio, así que rozarse ya cuenta como el
    // mismo gesto. El margen es pequeño a propósito: así el desplazamiento no se
    // puede acumular y dos círculos separados siguen siendo acciones distintas.
    let margen = 0.15 * lado.max(otro_lado);
    let (centro_x, centro_y) = (
        region.x + region.ancho / 2.0,
        region.y + region.alto / 2.0,
    );
    let (otro_x, otro_y) = (
        otra.x + otra.ancho / 2.0,
        otra.y + otra.alto / 2.0,
    );
    (centro_x - otro_x).hypot(centro_y - otro_y) <= lado / 2.0 + otro_lado / 2.0 + margen
}

fn situar_en_pantallas(acciones: &mut [Accion], pantallas: &[Pantalla]) {
    for accion in acciones.iter_mut() {
        let (centro_x, centro_y) = (
            accion.region.x + accion.region.ancho / 2.0,
            accion.region.y + accion.region.alto / 2.0,
        );
        let mut encontrada = None;
        for pantalla in pantallas {
            if centro_x >= pantalla.x
                && centro_x <= pantalla.x + pantalla.ancho
                && centro_y >= pantalla.y
                && centro_y <= pantalla.y + pantalla.alto
            {
                encontrada = Some(pantalla);
                break;
            }
        }
        if let Some(pantalla) = encontrada {
            // La región se recorta a la pantalla: un clic junto al borde no debe
            // dejar una caja fuera del escritorio.
            accion.region.x = round2(
                accion
                    .region
                    .x
                    .clamp(pantalla.x, (pantalla.x + pantalla.ancho - accion.region.ancho).max(pantalla.x)),
            );
            accion.region.y = round2(
                accion
                    .region
                    .y
                    .clamp(pantalla.y, (pantalla.y + pantalla.alto - accion.region.alto).max(pantalla.y)),
            );
            accion.pantalla = Some(pantalla.nombre.clone());
        }
    }
}

/// Recorrido acumulado del trazo, en píxeles.
fn recorrido(puntos: &[Punto]) -> f64 {
    puntos
        .windows(2)
        .map(|par| par[0].distancia(par[1]))
        .sum()
}

/// Remuestrea el trazo cada `paso` píxeles: así el análisis no depende de la
/// velocidad con la que se movió el ratón ni de la frecuencia de muestreo.
fn remuestrear(puntos: &[Punto], paso: f64) -> Vec<Punto> {
    if puntos.len() < 2 || paso <= 0.0 {
        return puntos.to_vec();
    }
    let mut salida = vec![puntos[0]];
    let mut ancla = puntos[0];
    for &punto in &puntos[1..] {
        let mut distancia = punto.distancia(ancla);
        while distancia >= paso {
            let fraccion = paso / distancia;
            let nuevo = Punto {
                t: ancla.t + ((punto.t.saturating_sub(ancla.t)) as f64 * fraccion) as u64,
                x: ancla.x + (punto.x - ancla.x) * fraccion,
                y: ancla.y + (punto.y - ancla.y) * fraccion,
            };
            salida.push(nuevo);
            ancla = nuevo;
            distancia = punto.distancia(ancla);
        }
    }
    if let Some(ultimo) = puntos.last()
        && ultimo.distancia(ancla) > 0.5
    {
        salida.push(*ultimo);
    }
    salida
}

/// Media móvil de una serie (ventana centrada).
fn media_movil(serie: &[f64], ventana: usize) -> Vec<f64> {
    if ventana <= 1 || serie.len() < ventana {
        return serie.to_vec();
    }
    let mitad = ventana / 2;
    (0..serie.len())
        .map(|indice| {
            let desde = indice.saturating_sub(mitad);
            let hasta = (indice + mitad + 1).min(serie.len());
            let trozo = &serie[desde..hasta];
            trozo.iter().sum::<f64>() / trozo.len() as f64
        })
        .collect()
}

/// Índices de los extremos en los que el trazo cambia de sentido a lo largo de
/// un eje, con amplitud mínima para no contar el temblor del pulso.
fn puntos_de_giro(serie: &[f64], amplitud: f64) -> Vec<usize> {
    let mut giros = Vec::new();
    let mut direccion = 0.0f64;
    let mut extremo = serie.first().copied().unwrap_or(0.0);
    let mut indice_extremo = 0;
    for (indice, &valor) in serie.iter().enumerate().skip(1) {
        let delta = valor - extremo;
        if direccion == 0.0 {
            if delta.abs() >= amplitud {
                direccion = delta.signum();
                extremo = valor;
                indice_extremo = indice;
            }
        } else if delta * direccion < 0.0 {
            if delta.abs() >= amplitud {
                giros.push(indice_extremo);
                direccion = -direccion;
                extremo = valor;
                indice_extremo = indice;
            }
        } else {
            extremo = valor;
            indice_extremo = indice;
        }
    }
    giros
}

/// Reversiones de dirección a lo largo de un eje, con amplitud mínima para no
/// contar el temblor del pulso.
fn contar_reversiones(serie: &[f64], amplitud: f64) -> u32 {
    puntos_de_giro(serie, amplitud).len() as u32
}

/// Tramo `[desde, hasta)` del trazo que es el gesto, sin el traslado de llegada
/// ni el de salida.
///
/// Un trazo no empieza donde se dibuja el vaivén: antes hay un movimiento largo
/// hasta el sitio (y a veces otro al terminar). Ese traslado es mucho más largo
/// que un vaivén del gesto, así que se descarta cuando supera
/// `traslado_relativo` veces el vaivén mediano; si no, la región se estira hasta
/// donde arrancó el viaje y la acción empieza en un sitio donde no hubo gesto.
fn ventana_sin_traslados(remuestreado: &[Punto], umbrales: &Umbrales) -> (usize, usize) {
    let completo = (0, remuestreado.len());
    if remuestreado.len() < 8 {
        return completo;
    }
    let xs: Vec<f64> = remuestreado.iter().map(|p| p.x).collect();
    let ys: Vec<f64> = remuestreado.iter().map(|p| p.y).collect();
    let ancho = xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - xs.iter().cloned().fold(f64::INFINITY, f64::min);
    let alto = ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - ys.iter().cloned().fold(f64::INFINITY, f64::min);
    // El eje que más vaivenea es el del gesto; en empate, el más largo.
    let serie = media_movil(if ancho >= alto { &xs } else { &ys }, 3);
    let largo = ancho.max(alto);
    let amplitud = umbrales
        .reversion_amplitud_px
        .max(umbrales.reversion_amplitud_relativa * largo);
    let giros = puntos_de_giro(&serie, amplitud);
    if giros.len() < 2 {
        return completo;
    }
    let mut amplitudes: Vec<f64> = giros
        .windows(2)
        .map(|par| (serie[par[1]] - serie[par[0]]).abs())
        .collect();
    amplitudes.sort_by(f64::total_cmp);
    let mediana = amplitudes[amplitudes.len() / 2];
    if mediana < 1.0 {
        return completo;
    }
    let tope = umbrales.traslado_relativo * mediana;
    let primer_giro = giros[0];
    let ultimo_giro = giros[giros.len() - 1];
    let mut ventana = (0, remuestreado.len());
    if (serie[primer_giro] - serie[0]).abs() > tope {
        ventana.0 = primer_giro;
    }
    if (serie[serie.len() - 1] - serie[ultimo_giro]).abs() > tope {
        ventana.1 = ultimo_giro + 1;
    }
    // Un recorte que deje el tramo sin puntos suficientes no aporta nada.
    if ventana.1 <= ventana.0 + 3 {
        return completo;
    }
    ventana
}

/// Medidas por eje de la caja: tamaño y número de vaivenes a lo ancho y a lo
/// alto. Se mide sobre la caja (y no sobre un eje principal) porque un trazo
/// humano se desvía: al subrayar, la mano va y vuelve en horizontal aunque la
/// nube de puntos sea casi cuadrada.
#[derive(Debug, Clone, Copy)]
struct Ejes {
    ancho: f64,
    alto: f64,
    reversiones_x: u32,
    reversiones_y: u32,
}

impl Ejes {
    /// Lado corto / lado largo: 1.0 es una caja cuadrada.
    fn cuadratura(&self) -> f64 {
        let largo = self.ancho.max(self.alto);
        if largo < 1.0 {
            return 0.0;
        }
        self.ancho.min(self.alto) / largo
    }
}

fn analizar_ejes(remuestreado: &[Punto], umbrales: &Umbrales) -> Ejes {
    let xs: Vec<f64> = remuestreado.iter().map(|p| p.x).collect();
    let ys: Vec<f64> = remuestreado.iter().map(|p| p.y).collect();
    let ancho = xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - xs.iter().cloned().fold(f64::INFINITY, f64::min);
    let alto = ys.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - ys.iter().cloned().fold(f64::INFINITY, f64::min);
    // La amplitud crece con el eje: en un gesto grande, un vaivén pequeño es
    // temblor de la mano, no una vuelta del trazo.
    let amplitud = |largo: f64| {
        umbrales
            .reversion_amplitud_px
            .max(umbrales.reversion_amplitud_relativa * largo)
    };
    Ejes {
        ancho,
        alto,
        reversiones_x: contar_reversiones(&media_movil(&xs, 3), amplitud(ancho)),
        reversiones_y: contar_reversiones(&media_movil(&ys, 3), amplitud(alto)),
    }
}

/// Giro del trazo: `(vueltas netas, consistencia)`. Las vueltas son el giro con
/// signo acumulado entre 2π; la consistencia es qué fracción de todo el giro
/// (en valor absoluto) va en el mismo sentido, así que 1.0 es un trazo que gira
/// siempre igual y valores bajos son vaivenes que se cancelan.
fn giro(remuestreado: &[Punto]) -> (f64, f64) {
    if remuestreado.len() < 4 {
        return (0.0, 0.0);
    }
    let salto = 3.min(remuestreado.len() - 1);
    let mut anterior: Option<f64> = None;
    let mut total = 0.0;
    let mut absoluto = 0.0;
    for indice in 0..(remuestreado.len() - salto) {
        let desde = remuestreado[indice];
        let hasta = remuestreado[indice + salto];
        let (dx, dy) = (hasta.x - desde.x, hasta.y - desde.y);
        if dx.hypot(dy) < 1.0 {
            continue;
        }
        let angulo = dy.atan2(dx);
        if let Some(previo) = anterior {
            let mut delta = angulo - previo;
            while delta > std::f64::consts::PI {
                delta -= TAU;
            }
            while delta < -std::f64::consts::PI {
                delta += TAU;
            }
            total += delta;
            absoluto += delta.abs();
        }
        anterior = Some(angulo);
    }
    let vueltas = total.abs() / TAU;
    let consistencia = if absoluto > 0.0 {
        (total.abs() / absoluto).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (vueltas, consistencia)
}

/// Tramos `[desde, hasta)` que completan una vuelta, con el mismo criterio de
/// giro que `vueltas`. Un trazo que encadena circulitos da varias vueltas: cada
/// tramo es un círculo propio, y la última vuelta incompleta se descarta.
fn tramos_de_vuelta(remuestreado: &[Punto], umbrales: &Umbrales) -> Vec<(usize, usize)> {
    if remuestreado.len() < 4 {
        return Vec::new();
    }
    let salto = 3.min(remuestreado.len() - 1);
    let mut tramos = Vec::new();
    let mut inicio = 0;
    let mut acumulado = 0.0;
    let mut anterior: Option<f64> = None;
    // La ventana se recorta al final del trazo para no perder la última vuelta,
    // que es justo donde acaba el gesto del usuario.
    for indice in 0..remuestreado.len() {
        let hasta_indice = (indice + salto).min(remuestreado.len() - 1);
        let desde = remuestreado[indice];
        let hasta = remuestreado[hasta_indice];
        let (dx, dy) = (hasta.x - desde.x, hasta.y - desde.y);
        if dx.hypot(dy) < 1.0 {
            continue;
        }
        let angulo = dy.atan2(dx);
        if let Some(previo) = anterior {
            let mut delta = angulo - previo;
            while delta > std::f64::consts::PI {
                delta -= TAU;
            }
            while delta < -std::f64::consts::PI {
                delta += TAU;
            }
            acumulado += delta;
            if acumulado.abs() >= TAU && hasta_indice > inicio {
                // El excedente del giro pasa a la vuelta siguiente: si se
                // reiniciara a cero, el desfase de cada corte se acumularía y la
                // última vuelta del gesto se perdería.
                tramos.push((inicio, hasta_indice));
                inicio = hasta_indice;
                acumulado -= TAU * acumulado.signum();
            }
        }
        anterior = Some(angulo);
    }
    // El gesto puede terminar cerrando la vuelta: cuenta como un círculo más.
    if inicio < remuestreado.len() - 1 && acumulado.abs() / TAU >= umbrales.vueltas_circulo {
        tramos.push((inicio, remuestreado.len()));
    }
    tramos
}

/// Círculo a partir de un tramo que da una vuelta completa. `crudos` es cuántos
/// puntos de movimiento (sin remuestrear) forman el tramo.
///
/// El tramo ya da una vuelta por construcción, así que no se le vuelven a pedir
/// giro ni cierre: los extremos del corte no son el principio y el final del
/// gesto del usuario. Lo que sí se exige es un radio estable, que es lo que
/// distingue un círculo de un garabato con vueltas.
fn circulo_de_tramo(tramo: &[Punto], crudos: usize, umbrales: &Umbrales) -> Option<Accion> {
    if tramo.len() < 8 {
        return None;
    }
    let ratio = ratio_radial(tramo);
    if ratio > umbrales.radio_consistencia {
        return None;
    }
    // El giro tiene que ir siempre en el mismo sentido: un vaivén también
    // completa 2π de giro acumulado, pero alternando a favor y en contra.
    let (_, consistencia) = giro(tramo);
    if consistencia < umbrales.giro_consistente {
        return None;
    }
    let caja = Caja::desde_puntos(tramo);
    let inicio = tramo[0].t;
    let fin = tramo[tramo.len() - 1].t;
    let ejes = analizar_ejes(tramo, umbrales);
    // Cuanto más se acerca el radio mayor al medio, más redondo es el trazo.
    let redondez = ((umbrales.radio_consistencia - ratio) / (umbrales.radio_consistencia - 1.0))
        .clamp(0.0, 1.0);
    Some(Accion {
        id: 0,
        tipo: TipoAccion::Circulo,
        inicio_ms: inicio,
        fin_ms: fin,
        duracion_ms: fin.saturating_sub(inicio),
        region: caja.expandida(MARGEN_REGION_PX),
        boton: None,
        orientacion: None,
        pantalla: None,
        recorte: None,
        repeticiones: 1,
        confianza: round2(0.6 + 0.35 * redondez),
        pistas: Pistas {
            puntos: crudos,
            duracion_ms: fin.saturating_sub(inicio),
            recorrido_px: round2(recorrido(tramo)),
            reversiones_x: ejes.reversiones_x,
            reversiones_y: ejes.reversiones_y,
            vueltas: 1.0,
            consistencia_giro: round2(consistencia),
            cierre_relativo: round2(cierre_relativo(tramo)),
        },
    })
}

/// Relación entre el radio mayor y el medio: 1.0 es una circunferencia perfecta.
fn ratio_radial(remuestreado: &[Punto]) -> f64 {
    let total = remuestreado.len() as f64;
    let centro_x = remuestreado.iter().map(|p| p.x).sum::<f64>() / total;
    let centro_y = remuestreado.iter().map(|p| p.y).sum::<f64>() / total;
    let radios: Vec<f64> = remuestreado
        .iter()
        .map(|p| (p.x - centro_x).hypot(p.y - centro_y))
        .collect();
    let medio = radios.iter().sum::<f64>() / total;
    if medio < 1.0 {
        return f64::INFINITY;
    }
    radios.iter().cloned().fold(0.0, f64::max) / medio
}

/// Distancia entre el final y el inicio, relativa al radio medio: 0 es un
/// trazo cerrado y valores grandes, un trazo abierto.
fn cierre_relativo(remuestreado: &[Punto]) -> f64 {
    let total = remuestreado.len() as f64;
    let centro_x = remuestreado.iter().map(|p| p.x).sum::<f64>() / total;
    let centro_y = remuestreado.iter().map(|p| p.y).sum::<f64>() / total;
    let radio = remuestreado
        .iter()
        .map(|p| (p.x - centro_x).hypot(p.y - centro_y))
        .sum::<f64>()
        / total;
    if radio < 1.0 {
        return f64::INFINITY;
    }
    remuestreado[0].distancia(remuestreado[remuestreado.len() - 1]) / radio
}

/// Clasifica un trazo como círculo o zigzag. Lo que no encaja no se emite: es
/// preferible no inventar acciones. Un trazo que encadena varios circulitos
/// devuelve una acción por vuelta.
fn clasificar_forma(puntos: &[Punto], umbrales: &Umbrales) -> Vec<Accion> {
    if puntos.len() < 4 {
        return Vec::new();
    }
    let largo = recorrido(puntos);
    if largo < umbrales.recorrido_minimo_px {
        return Vec::new();
    }
    let remuestreado = remuestrear(puntos, umbrales.paso_muestreo_px);
    if remuestreado.len() < 4 {
        return Vec::new();
    }
    let caja = Caja::desde_puntos(&remuestreado);
    let ejes = analizar_ejes(&remuestreado, umbrales);
    let (giros, consistencia) = giro(&remuestreado);
    let cierre = cierre_relativo(&remuestreado);

    let inicio = puntos[0].t;
    let fin = puntos[puntos.len() - 1].t;
    let pistas = Pistas {
        puntos: puntos.len(),
        duracion_ms: fin.saturating_sub(inicio),
        recorrido_px: round2(largo),
        reversiones_x: ejes.reversiones_x,
        reversiones_y: ejes.reversiones_y,
        vueltas: round2(giros),
        consistencia_giro: round2(consistencia),
        cierre_relativo: round2(cierre),
    };
    let region = caja.expandida(MARGEN_REGION_PX);
    let minimas = f64::from(umbrales.reversiones_zigzag);

    // 1) Círculo: vuelta completa, radio estable y trazo cerrado. Cuando el
    // trazo encadena varios circulitos, la caja del conjunto sale alargada y no
    // describe el gesto: se trocea en vueltas y cada vuelta es un círculo.
    if giros >= umbrales.vueltas_circulo {
        let cuadrado = ejes.cuadratura() >= umbrales.circulo_cuadratura;
        // El cierre solo se puede medir aquí, donde el trazo es el gesto entero:
        // un tramo troceado acaba donde completa el giro, no donde empezó.
        if cuadrado
            && ratio_radial(&remuestreado) <= umbrales.radio_consistencia
            && cierre <= umbrales.circulo_cierre
            && consistencia >= umbrales.giro_consistente
        {
            let exceso = (giros - umbrales.vueltas_circulo).clamp(0.0, 1.0);
            return vec![Accion {
                id: 0,
                tipo: TipoAccion::Circulo,
                inicio_ms: inicio,
                fin_ms: fin,
                duracion_ms: fin.saturating_sub(inicio),
                region,
                boton: None,
                orientacion: None,
                pantalla: None,
                recorte: None,
                repeticiones: 1,
                confianza: round2(0.6 + 0.35 * exceso),
                pistas,
            }];
        }
        let circulos: Vec<Accion> = tramos_de_vuelta(&remuestreado, umbrales)
            .into_iter()
            .filter_map(|(desde, hasta)| {
                let tramo = &remuestreado[desde..hasta];
                let (tramo_inicio, tramo_fin) = (tramo.first()?.t, tramo.last()?.t);
                let crudos = puntos
                    .iter()
                    .filter(|punto| punto.t >= tramo_inicio && punto.t <= tramo_fin)
                    .count();
                circulo_de_tramo(tramo, crudos, umbrales)
            })
            .collect();
        if !circulos.is_empty() {
            return circulos;
        }
    }

    // 2) Vaivén: subrayar o repasar una línea. Va el último porque un círculo
    // también oscila en los dos ejes y se reconocería como zigzag.
    if ejes.ancho.max(ejes.alto) >= umbrales.zigzag_lado_minimo_px
        && (f64::from(ejes.reversiones_x) >= minimas || f64::from(ejes.reversiones_y) >= minimas)
    {
        let rx = f64::from(ejes.reversiones_x);
        let ry = f64::from(ejes.reversiones_y);
        // Sin «diagonal»: si ningún eje domina 1.5×, gana el que más vaivenea
        // (y en empate, el más largo, para no depender del orden de la lista).
        let orientacion = if rx >= umbrales.dominancia_eje * ry {
            Orientacion::Horizontal
        } else if ry >= umbrales.dominancia_eje * rx {
            Orientacion::Vertical
        } else if rx > ry || (rx == ry && ejes.ancho >= ejes.alto) {
            Orientacion::Horizontal
        } else {
            Orientacion::Vertical
        };
        let dominantes = rx.max(ry) / minimas;
        // Un traslado largo hasta el sitio del gesto (o al salir de él) no es
        // parte del vaivén: se recorta para que la región y los tiempos sean los
        // del zigzag y no los del viaje.
        let (desde, hasta) = ventana_sin_traslados(&remuestreado, umbrales);
        let (inicio, fin, region, pistas) = if desde == 0 && hasta == remuestreado.len() {
            (inicio, fin, region, pistas)
        } else {
            let tramo = &remuestreado[desde..hasta];
            let (tramo_inicio, tramo_fin) = (tramo[0].t, tramo[tramo.len() - 1].t);
            let crudos: Vec<Punto> = puntos
                .iter()
                .copied()
                .filter(|punto| punto.t >= tramo_inicio && punto.t <= tramo_fin)
                .collect();
            let ejes_tramo = analizar_ejes(tramo, umbrales);
            let (vueltas, consistencia) = giro(tramo);
            (
                tramo_inicio,
                tramo_fin,
                Caja::desde_puntos(tramo).expandida(MARGEN_REGION_PX),
                Pistas {
                    puntos: crudos.len(),
                    duracion_ms: tramo_fin.saturating_sub(tramo_inicio),
                    recorrido_px: round2(recorrido(&crudos)),
                    reversiones_x: ejes_tramo.reversiones_x,
                    reversiones_y: ejes_tramo.reversiones_y,
                    vueltas: round2(vueltas),
                    consistencia_giro: round2(consistencia),
                    cierre_relativo: round2(cierre_relativo(tramo)),
                },
            )
        };
        return vec![Accion {
            id: 0,
            tipo: TipoAccion::Zigzag,
            inicio_ms: inicio,
            fin_ms: fin,
            duracion_ms: fin.saturating_sub(inicio),
            region,
            boton: None,
            orientacion: Some(orientacion),
            pantalla: None,
            recorte: None,
            repeticiones: 1,
            confianza: round2((0.6 + 0.35 * (dominantes - 1.0)).clamp(0.6, 0.95)),
            pistas,
        }];
    }

    Vec::new()
}

/// Dos ventanas temporales se solapan si comparten algún instante.
fn solapan(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// Clic, doble clic y arrastre a partir de las pulsaciones de botón. Un clic es
/// pulsar y soltar sin moverse en menos de `clic_max_ms`; el resto (moverse, o
/// mantener el botón pulsado) es arrastre.
fn acciones_de_pulsaciones(
    huella: &Huella,
    ya_detectadas: &[Accion],
    umbrales: &Umbrales,
) -> Vec<Accion> {
    let libres: Vec<&Pulsacion> = huella
        .pulsaciones
        .iter()
        .filter(|pulsacion| {
            !ya_detectadas.iter().any(|accion| {
                solapan(
                    (pulsacion.inicio, pulsacion.fin),
                    (accion.inicio_ms, accion.fin_ms),
                )
            })
        })
        .collect();

    let mut salida = Vec::new();
    let mut indice = 0;
    while indice < libres.len() {
        let actual = libres[indice];
        let corta = actual.distancia() < crate::model::DRAG_THRESHOLD_PX;
        // Un clic es pulsar y soltar sin moverse y en menos de `clic_max_ms`.
        let es_clic = corta && actual.duracion() < umbrales.clic_max_ms;
        if es_clic
            && let Some(siguiente) = libres.get(indice + 1)
            && siguiente.boton == actual.boton
            && siguiente.distancia() < crate::model::DRAG_THRESHOLD_PX
            && siguiente.duracion() < umbrales.clic_max_ms
            && siguiente.inicio.saturating_sub(actual.fin) <= umbrales.doble_clic_ms
            && (siguiente.x0 - actual.x0).hypot(siguiente.y0 - actual.y0)
                <= umbrales.doble_clic_distancia_px
        {
            let ventana = (actual.inicio, siguiente.fin);
            salida.push(Accion {
                id: 0,
                tipo: TipoAccion::DobleClic,
                inicio_ms: ventana.0,
                fin_ms: ventana.1,
                duracion_ms: ventana.1.saturating_sub(ventana.0),
                region: Caja::centrada((actual.x0, actual.y0), umbrales.radio_objetivo_px * 2.0)
                    .expandida(0.0),
                boton: Some(actual.boton.clone()),
                orientacion: None,
                pantalla: None,
                recorte: None,
                repeticiones: 1,
                confianza: 0.95,
                pistas: Pistas {
                    puntos: 2,
                    duracion_ms: ventana.1.saturating_sub(ventana.0),
                    recorrido_px: 0.0,
                    reversiones_x: 0,
                    reversiones_y: 0,
                    vueltas: 0.0,
                    consistencia_giro: 0.0,
                    cierre_relativo: 0.0,
                },
            });
            indice += 2;
            continue;
        }

        // Toda pulsación es clic o arrastre: mantener el botón sin moverse
        // también es arrastre (no hay un tipo propio para la pulsación larga).
        let tipo = if es_clic {
            TipoAccion::Clic
        } else {
            TipoAccion::Arrastre
        };
        let region = if corta {
            Caja::centrada((actual.x0, actual.y0), umbrales.radio_objetivo_px * 2.0).expandida(0.0)
        } else {
            Caja::desde_esquinas((actual.x0, actual.y0), (actual.x1, actual.y1))
                .expandida(MARGEN_REGION_PX)
        };
        salida.push(Accion {
            id: 0,
            tipo,
            inicio_ms: actual.inicio,
            fin_ms: actual.fin,
            duracion_ms: actual.fin.saturating_sub(actual.inicio),
            region,
            boton: Some(actual.boton.clone()),
            orientacion: None,
            pantalla: None,
            recorte: None,
            repeticiones: 1,
            confianza: if es_clic { 0.9 } else { 0.85 },
            pistas: Pistas {
                puntos: 2,
                duracion_ms: actual.fin.saturating_sub(actual.inicio),
                recorrido_px: round2(actual.distancia()),
                reversiones_x: 0,
                reversiones_y: 0,
                vueltas: 0.0,
                consistencia_giro: 0.0,
                cierre_relativo: 0.0,
            },
        });
        indice += 1;
    }
    salida
}

/// `acciones_detectadas.json` junto al JSON de la sesión, a partir de los
/// eventos en memoria (lo llama el guardado de la sesión). `offset_video_ms` es
/// el instante de sesión del primer fotograma del MP4, para recortar la
/// miniatura de cada acción en el momento correcto.
pub fn escribir(
    sesion_json: &Path,
    eventos: &[RecordedEvent],
    offset_video_ms: u64,
) -> Result<(PathBuf, usize), String> {
    let umbrales = Umbrales::default();
    let pantallas = pantallas_actuales();
    let mut acciones = detectar(eventos, &pantallas, &umbrales);
    for aviso in recortar_acciones(sesion_json, &mut acciones, &pantallas, offset_video_ms) {
        eprintln!("Aviso: miniatura: {aviso}");
    }
    let destino = escribir_documento(sesion_json, &acciones, &pantallas, &umbrales)?;
    Ok((destino, acciones.len()))
}

/// Recalcula las acciones de una sesión ya guardada (`--analizar`), sin volver
/// a grabar: sirve para ajustar umbrales contra grabaciones reales.
pub fn analizar_archivo(sesion_json: &Path) -> Result<(PathBuf, Vec<Accion>), String> {
    let texto = std::fs::read_to_string(sesion_json)
        .map_err(|error| format!("no se pudo leer {}: {error}", sesion_json.display()))?;
    let sesion: SesionLeida = serde_json::from_str(&texto)
        .map_err(|error| format!("{} no es un session_events.json válido: {error}", sesion_json.display()))?;
    let huella = sesion.huella();
    let umbrales = Umbrales::default();
    let pantallas = pantallas_actuales();
    let mut acciones = detectar_huella(&huella, &umbrales);
    situar_en_pantallas(&mut acciones, &pantallas);
    for aviso in recortar_acciones(sesion_json, &mut acciones, &pantallas, sesion.offset_video_ms())
    {
        eprintln!("Aviso: miniatura: {aviso}");
    }
    let destino = escribir_documento(sesion_json, &acciones, &pantallas, &umbrales)?;
    Ok((destino, acciones))
}

/// MP4 de la sesión y su geometría, para pasar de coordenadas del escritorio a
/// píxeles del fotograma.
struct Video {
    ruta: PathBuf,
    ancho: f64,
    alto: f64,
    /// Instante de sesión del primer fotograma.
    offset_ms: u64,
}

/// Sondea el MP4 de la sesión (tamaño del fotograma) con `ffprobe`.
fn sondear_video(sesion_json: &Path, offset_ms: u64) -> Option<Video> {
    let ruta = sesion_json.with_extension("mp4");
    if !ruta.is_file() {
        return None;
    }
    let ffprobe = crate::video::locate_binary("ffprobe", "FFPROBE_BIN")?;
    let salida = std::process::Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height",
            "-of",
            "csv=p=0:s=x",
        ])
        .arg(&ruta)
        .output()
        .ok()?;
    let texto = String::from_utf8_lossy(&salida.stdout);
    let tamano = texto.trim();
    let (ancho, alto) = tamano
        .split_once('x')
        .or_else(|| tamano.split_once(','))?;
    Some(Video {
        ruta,
        ancho: ancho.trim().parse().ok()?,
        alto: alto.trim().parse().ok()?,
        offset_ms,
    })
}

/// Recorta del MP4 una miniatura por acción y la guarda en `acciones/<id>.png`,
/// todas en una sola pasada de `ffmpeg`: una decodificación del vídeo en lugar
/// de un proceso por miniatura. Los fallos se devuelven como avisos: una
/// miniatura que no sale no debe estropear el guardado de la sesión.
fn recortar_acciones(
    sesion_json: &Path,
    acciones: &mut [Accion],
    pantallas: &[Pantalla],
    offset_ms: u64,
) -> Vec<String> {
    if acciones.is_empty() {
        return Vec::new();
    }
    let Some(video) = sondear_video(sesion_json, offset_ms) else {
        return vec!["no se pudo leer el MP4 de la sesión".to_owned()];
    };
    let Some(ffmpeg) = crate::video::locate_binary("ffmpeg", "FFMPEG_BIN") else {
        return vec!["ffmpeg no está instalado".to_owned()];
    };
    // Origen y tamaño del escritorio en coordenadas lógicas. Sin layout se
    // supone que el vídeo empieza en (0, 0) y que un píxel es un píxel.
    let (origen, logico) = if pantallas.is_empty() {
        ((0.0, 0.0), (video.ancho, video.alto))
    } else {
        let min_x = pantallas.iter().map(|p| p.x).fold(f64::INFINITY, f64::min);
        let min_y = pantallas.iter().map(|p| p.y).fold(f64::INFINITY, f64::min);
        let max_x = pantallas
            .iter()
            .map(|p| p.x + p.ancho)
            .fold(f64::NEG_INFINITY, f64::max);
        let max_y = pantallas
            .iter()
            .map(|p| p.y + p.alto)
            .fold(f64::NEG_INFINITY, f64::max);
        ((min_x, min_y), (max_x - min_x, max_y - min_y))
    };
    if logico.0 < 1.0 || logico.1 < 1.0 {
        return vec!["el escritorio no tiene tamaño".to_owned()];
    }
    let escala = (video.ancho / logico.0, video.alto / logico.1);
    let carpeta = sesion_json
        .parent()
        .unwrap_or(Path::new("."))
        .join(CARPETA_RECORTES);
    if let Err(error) = std::fs::create_dir_all(&carpeta) {
        return vec![format!("no se pudo crear {}: {error}", carpeta.display())];
    }
    let mut avisos = Vec::new();
    let mut pendientes: Vec<(usize, Recorte)> = Vec::new();
    for (indice, accion) in acciones.iter().enumerate() {
        match preparar_recorte(&video, &carpeta, accion, origen, escala) {
            Ok(recorte) => pendientes.push((indice, recorte)),
            Err(aviso) => avisos.push(format!("acción {}: {aviso}", accion.id)),
        }
    }
    if pendientes.is_empty() {
        return avisos;
    }
    let recortes: Vec<&Recorte> = pendientes.iter().map(|(_, recorte)| recorte).collect();
    if let Some(aviso) = extraer_recortes(&ffmpeg, &video, &recortes) {
        avisos.push(aviso);
    }
    for (indice, recorte) in pendientes {
        // `ffmpeg` termina con éxito aunque una rama del filtro no llegue a
        // producir fotograma (una acción posterior al final del vídeo, por
        // ejemplo): lo que decide es que el PNG exista.
        if std::fs::metadata(&recorte.destino).is_ok_and(|meta| meta.len() > 0) {
            acciones[indice].recorte = Some(format!("{CARPETA_RECORTES}/{}", recorte.nombre));
        } else {
            std::fs::remove_file(&recorte.destino).ok();
            avisos.push(format!(
                "acción {}: ffmpeg no dejó imagen",
                acciones[indice].id
            ));
        }
    }
    avisos
}

/// Fotograma que hay que extraer del MP4 para una acción: instante, tamaño y
/// esquina, ya en píxeles del vídeo.
struct Recorte {
    /// Instante del fotograma dentro del vídeo, en segundos.
    segundos: f64,
    ancho: u32,
    alto: u32,
    x: u32,
    y: u32,
    /// Nombre del PNG dentro de `acciones/`.
    nombre: String,
    destino: PathBuf,
}

fn preparar_recorte(
    video: &Video,
    carpeta: &Path,
    accion: &Accion,
    origen: (f64, f64),
    escala: (f64, f64),
) -> Result<Recorte, String> {
    let x = (accion.region.x - origen.0) * escala.0;
    let y = (accion.region.y - origen.1) * escala.1;
    let ancho = accion.region.ancho * escala.0;
    let alto = accion.region.alto * escala.1;
    let margen = (MARGEN_RECORTE_RELATIVO * ancho.min(alto))
        .clamp(MARGEN_RECORTE_MINIMO_PX, MARGEN_RECORTE_MAXIMO_PX);
    let izquierda = (x - margen).round().max(0.0);
    let arriba = (y - margen).round().max(0.0);
    let derecha = (x + ancho + margen).round().min(video.ancho);
    let abajo = (y + alto + margen).round().min(video.alto);
    // El vídeo es yuv420p: el recorte debe tener lados pares.
    let recorte_ancho = ((derecha - izquierda) / 2.0).floor() * 2.0;
    let recorte_alto = ((abajo - arriba) / 2.0).floor() * 2.0;
    if recorte_ancho < 2.0 || recorte_alto < 2.0 {
        return Err("la región cae fuera del vídeo".to_owned());
    }
    let nombre = format!("{}.png", accion.id);
    Ok(Recorte {
        segundos: accion.inicio_ms.saturating_sub(video.offset_ms) as f64 / 1000.0,
        ancho: recorte_ancho as u32,
        alto: recorte_alto as u32,
        x: izquierda as u32,
        y: arriba as u32,
        destino: carpeta.join(&nombre),
        nombre,
    })
}

/// Grafo de filtros del comando único: un `select` + `crop` por miniatura.
fn filtro_recortes(recortes: &[&Recorte]) -> String {
    let varias = recortes.len() > 1;
    let mut partes: Vec<String> = Vec::new();
    if varias {
        // Cada rama necesita su propia copia del flujo de entrada.
        let mut ramas = format!("[0:v]split={}", recortes.len());
        for indice in 0..recortes.len() {
            ramas.push_str(&format!("[s{indice}]"));
        }
        partes.push(ramas);
    }
    for (indice, recorte) in recortes.iter().enumerate() {
        let entrada = if varias {
            format!("[s{indice}]")
        } else {
            "[0:v]".to_owned()
        };
        partes.push(format!(
            "{entrada}select='gte(t,{:.3})',crop={}:{}:{}:{}[o{indice}]",
            recorte.segundos, recorte.ancho, recorte.alto, recorte.x, recorte.y
        ));
    }
    partes.join(";")
}

/// Extrae todas las miniaturas en una sola pasada de `ffmpeg`: decodifica el
/// MP4 una vez y deja un PNG por acción. Devuelve el aviso global si el proceso
/// falló; los PNG que sí se crearon se comprueban después uno a uno.
fn extraer_recortes(ffmpeg: &Path, video: &Video, recortes: &[&Recorte]) -> Option<String> {
    if recortes.is_empty() {
        return None;
    }
    let mut comando = std::process::Command::new(ffmpeg);
    comando
        .args(["-hide_banner", "-loglevel", "error"])
        // Un solo hilo: sacar miniaturas no debe poner la máquina a tope.
        .args(["-threads", "1"])
        .args(["-an", "-sn"])
        .arg("-i")
        .arg(&video.ruta)
        .arg("-filter_complex")
        .arg(filtro_recortes(recortes));
    for (indice, recorte) in recortes.iter().enumerate() {
        comando
            .arg("-map")
            .arg(format!("[o{indice}]"))
            .args(["-frames:v", "1", "-fps_mode", "passthrough"])
            .arg("-y")
            .arg(&recorte.destino);
    }
    let salida = match comando.output() {
        Ok(salida) => salida,
        Err(error) => return Some(format!("no se pudo lanzar ffmpeg: {error}")),
    };
    if salida.status.success() {
        return None;
    }
    let detalle = String::from_utf8_lossy(&salida.stderr);
    let cola = detalle
        .lines()
        .rev()
        .find(|linea| !linea.trim().is_empty())
        .unwrap_or("ffmpeg no dejó imagen")
        .trim()
        .to_owned();
    Some(format!("ffmpeg: {cola}"))
}

fn escribir_documento(
    sesion_json: &Path,
    acciones: &[Accion],
    pantallas: &[Pantalla],
    umbrales: &Umbrales,
) -> Result<PathBuf, String> {
    let destino = sesion_json.with_file_name(ARCHIVO);
    let sesion = sesion_json
        .file_name()
        .map_or_else(String::new, |nombre| nombre.to_string_lossy().into_owned());
    let documento = Documento {
        version: VERSION,
        generado_en_unix_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |transcurrido| transcurrido.as_millis() as u64),
        sesion: &sesion,
        umbrales,
        pantallas,
        acciones,
    };
    let mut json = serde_json::to_vec_pretty(&documento)
        .map_err(|error| format!("no se pudo serializar el documento: {error}"))?;
    json.push(b'\n');
    std::fs::write(&destino, &json)
        .map_err(|error| format!("no se pudo escribir {}: {error}", destino.display()))?;
    Ok(destino)
}

#[derive(Serialize)]
struct Documento<'a> {
    version: u32,
    generado_en_unix_ms: u64,
    sesion: &'a str,
    umbrales: &'a Umbrales,
    pantallas: &'a [Pantalla],
    acciones: &'a [Accion],
}

/// Lectura mínima de un `session_events.json`: solo lo que necesita el análisis
/// geométrico. Los eventos de teclado y rueda se descartan a propósito.
#[derive(Deserialize)]
struct SesionLeida {
    #[serde(default)]
    events: Vec<EventoLeido>,
    #[serde(default)]
    video: Option<VideoLeido>,
}

/// Del bloque `video` del JSON solo interesa cuándo empieza el MP4.
#[derive(Deserialize)]
struct VideoLeido {
    #[serde(default)]
    start_offset_ms: u64,
    #[serde(default)]
    first_frame_offset_ms: Option<u64>,
}

impl SesionLeida {
    /// Milisegundos de sesión del primer fotograma del MP4.
    fn offset_video_ms(&self) -> u64 {
        self.video
            .as_ref()
            .map(|video| video.first_frame_offset_ms.unwrap_or(video.start_offset_ms))
            .unwrap_or(0)
    }

    fn huella(&self) -> Huella {
        let mut huella = Huella::default();
        let mut pulsados: Vec<(String, u64, f64, f64)> = Vec::new();
        for evento in &self.events {
            match evento {
                EventoLeido::MouseMove {
                    timestamp_ms,
                    x,
                    y,
                } => huella.puntos.push(Punto {
                    t: *timestamp_ms,
                    x: *x,
                    y: *y,
                }),
                EventoLeido::MouseDown {
                    timestamp_ms,
                    x,
                    y,
                    button,
                } => {
                    huella.cortes.push(*timestamp_ms);
                    pulsados.push((button.clone(), *timestamp_ms, *x, *y));
                }
                EventoLeido::MouseUp {
                    timestamp_ms,
                    x,
                    y,
                    button,
                } => {
                    huella.cortes.push(*timestamp_ms);
                    if let Some(indice) = pulsados.iter().rposition(|(boton, ..)| *boton == *button) {
                        let (boton, inicio, x0, y0) = pulsados.remove(indice);
                        huella.pulsaciones.push(Pulsacion {
                            boton,
                            inicio,
                            fin: *timestamp_ms,
                            x0,
                            y0,
                            x1: *x,
                            y1: *y,
                        });
                    }
                }
                EventoLeido::Otro => {}
            }
        }
        huella.pulsaciones.sort_by_key(|pulsacion| pulsacion.inicio);
        huella.cortes.sort_unstable();
        huella
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum EventoLeido {
    MouseMove {
        timestamp_ms: u64,
        x: f64,
        y: f64,
    },
    MouseDown {
        timestamp_ms: u64,
        x: f64,
        y: f64,
        button: String,
    },
    MouseUp {
        timestamp_ms: u64,
        x: f64,
        y: f64,
        button: String,
    },
    /// Teclas, rueda, arrastres resumidos y cualquier evento futuro.
    #[serde(other)]
    Otro,
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use crate::model::{Gesture, MouseButton};

    fn movimiento(t: u64, x: f64, y: f64) -> RecordedEvent {
        RecordedEvent::MouseMove {
            timestamp_ms: t,
            x,
            y,
        }
    }

    fn pulsacion(t: u64, x: f64, y: f64) -> [RecordedEvent; 2] {
        [
            RecordedEvent::MouseDown {
                timestamp_ms: t,
                x,
                y,
                button: MouseButton::Left,
            },
            RecordedEvent::MouseUp {
                timestamp_ms: t + 60,
                x,
                y,
                button: MouseButton::Left,
                gesture: Gesture::Click,
            },
        ]
    }

    fn analizar(eventos: &[RecordedEvent]) -> Vec<Accion> {
        detectar(eventos, &[], &Umbrales::default())
    }

    /// Dos vueltas de circunferencia de 120 px de radio, en sentido horario.
    fn circulo(t0: u64, vueltas: f64) -> Vec<RecordedEvent> {
        let pasos = (vueltas * 90.0).round() as u64;
        (0..=pasos)
            .map(|indice| {
                let angulo = (indice as f64 / 90.0) * TAU;
                movimiento(
                    t0 + indice * 16,
                    500.0 + 120.0 * angulo.cos(),
                    500.0 + 120.0 * angulo.sin(),
                )
            })
            .collect()
    }

    /// Cuatro pasadas horizontales sobre la misma banda: el gesto de subrayar.
    fn zigzag_horizontal(t0: u64) -> Vec<RecordedEvent> {
        let mut eventos = Vec::new();
        let mut t = t0;
        for pasada in 0..4 {
            let (desde, hasta) = if pasada % 2 == 0 {
                (300.0, 520.0)
            } else {
                (520.0, 300.0)
            };
            for paso in 0..=11 {
                let fraccion = paso as f64 / 11.0;
                let vaiven = if paso % 2 == 0 { 0.0 } else { 10.0 };
                eventos.push(movimiento(
                    t,
                    desde + (hasta - desde) * fraccion,
                    400.0 + vaiven,
                ));
                t += 16;
            }
        }
        eventos
    }

    #[test]
    fn un_circulo_con_dos_vueltas_se_reconoce() {
        let acciones = analizar(&circulo(0, 2.0));
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Circulo);
        assert!(acciones[0].pistas.vueltas >= 1.8, "vueltas: {acciones:#?}");
        assert_eq!(acciones[0].id, 1);
    }

    #[test]
    fn un_zigzag_horizontal_se_reconoce_como_subrayado() {
        let acciones = analizar(&zigzag_horizontal(0));
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Zigzag);
        assert_eq!(acciones[0].orientacion, Some(Orientacion::Horizontal));
        assert!(acciones[0].pistas.reversiones_x >= 3, "{acciones:#?}");
    }

    /// Vaivén plano que toca todo el borde de su propia caja: las pasadas de ida
    /// y vuelta cubren los lados largos y los extremos cubren los cortos, que
    /// caben en la tolerancia del perímetro. Es un vaivén, no un círculo.
    fn zigzag_plano_con_borde_cubierto(t0: u64) -> Vec<RecordedEvent> {
        let mut eventos = Vec::new();
        let mut t = t0;
        for (pasada, nivel) in [(0, 400.0), (1, 400.0), (2, 400.0), (3, 434.0), (4, 434.0)] {
            let (desde, hasta) = if pasada % 2 == 0 {
                (200.0, 640.0)
            } else {
                (640.0, 200.0)
            };
            for paso in 0..=22 {
                let fraccion = f64::from(paso) / 22.0;
                eventos.push(movimiento(t, desde + (hasta - desde) * fraccion, nivel));
                t += 8;
            }
        }
        eventos
    }

    #[test]
    fn un_vaiven_plano_es_un_zigzag_horizontal() {
        let umbrales = Umbrales::default();
        let acciones = analizar(&zigzag_plano_con_borde_cubierto(0));
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Zigzag, "{acciones:#?}");
        assert_eq!(acciones[0].orientacion, Some(Orientacion::Horizontal));
        assert!(acciones[0].pistas.reversiones_x >= umbrales.reversiones_zigzag);
    }

    /// Circulitos pequeños (~90 px de diámetro) dibujados uno detrás de otro, con
    /// el centro desplazándose un poco en cada vuelta: la caja del trazo completo
    /// sale alargada aunque cada vuelta sea un círculo.
    fn circulitos(t0: u64, separacion: f64, vueltas: u32) -> Vec<RecordedEvent> {
        let mut eventos = Vec::new();
        let mut t = t0;
        for indice in 0..vueltas {
            let centro_x = 300.0 + f64::from(indice) * separacion;
            for paso in 0..=30 {
                let angulo = (f64::from(paso) / 30.0) * TAU;
                eventos.push(movimiento(
                    t,
                    centro_x + 45.0 * angulo.cos(),
                    400.0 + 45.0 * angulo.sin(),
                ));
                t += 16;
            }
        }
        eventos
    }

    #[test]
    fn un_circulo_repasado_en_el_mismo_sitio_es_una_accion_con_repeticiones() {
        let acciones = analizar(&circulitos(0, 10.0, 4));
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Circulo);
        assert_eq!(acciones[0].repeticiones, 4, "acciones: {acciones:#?}");
        // La región es la de un circulito, no la del trazo entero.
        assert!(acciones[0].region.ancho < 190.0, "acciones: {acciones:#?}");
    }

    #[test]
    fn dos_circulos_en_sitios_o_tamanos_distintos_no_se_fusionan() {
        let uno = Region {
            x: 100.0,
            y: 100.0,
            ancho: 90.0,
            alto: 90.0,
        };
        let al_lado = Region {
            x: 120.0,
            y: 100.0,
            ancho: 90.0,
            alto: 90.0,
        };
        let lejos = Region {
            x: 400.0,
            y: 100.0,
            ancho: 90.0,
            alto: 90.0,
        };
        let enorme = Region {
            x: 110.0,
            y: 100.0,
            ancho: 300.0,
            alto: 300.0,
        };
        // Dos círculos que se solapan son el mismo sitio aunque el centro se
        // haya desplazado más de un radio (repasar a mano no es exacto).
        let solapado = Region {
            x: 100.0,
            y: 220.0,
            ancho: 200.0,
            alto: 200.0,
        };
        let sin_tocar = Region {
            x: 100.0,
            y: 340.0,
            ancho: 200.0,
            alto: 200.0,
        };
        let grande = Region {
            x: 0.0,
            y: 0.0,
            ancho: 200.0,
            alto: 200.0,
        };
        let grande_solapado = Region {
            x: 0.0,
            y: 120.0,
            ancho: 200.0,
            alto: 200.0,
        };
        assert!(misma_zona(&uno, &al_lado));
        assert!(!misma_zona(&uno, &lejos));
        assert!(!misma_zona(&uno, &enorme));
        assert!(misma_zona(&grande, &grande_solapado));
        assert!(!misma_zona(&grande, &sin_tocar));
        // Caso real: dos círculos repasados que solo se rozan (179,7 px de
        // separación de centros con 179,5 px de suma de radios).
        let primero = Region {
            x: -2186.91,
            y: 725.25,
            ancho: 205.75,
            alto: 197.07,
        };
        let segundo = Region {
            x: -2056.71,
            y: 879.66,
            ancho: 178.17,
            alto: 162.03,
        };
        assert!(misma_zona(&primero, &segundo));
        // El repaso puede irse desplazando, pero no hasta otro sitio: la zona
        // acumulada no puede pasar del triple de una vuelta.
        let lejos_de_verdad = Region {
            x: 700.0,
            y: 0.0,
            ancho: 200.0,
            alto: 200.0,
        };
        assert!(extension_razonable(&grande, &grande_solapado));
        assert!(!extension_razonable(&grande, &lejos_de_verdad));
        // Caso real (sesión 8): 19 vueltas seguidas con una deriva de unos pocos
        // píxeles por vuelta. La zona acumulada sale más ancha que alta y la
        // vuelta siguiente también: el tope tiene que medirse con el lado mayor
        // de la vuelta, o un repaso largo se parte en dos acciones.
        let repaso_acumulado = Region {
            x: -880.54,
            y: 136.0,
            ancho: 321.65,
            alto: 191.29,
        };
        let vuelta_siguiente = Region {
            x: -774.0,
            y: 179.0,
            ancho: 231.8,
            alto: 109.8,
        };
        assert!(misma_zona(&repaso_acumulado, &vuelta_siguiente));
        assert!(extension_razonable(&repaso_acumulado, &vuelta_siguiente));
    }

    /// Vaivén realista: cinco pasadas largas mientras la mano se desvía poco a
    /// poco en el otro eje (una banda ancha, como al subrayar un párrafo).
    fn zigzag_ancho(t0: u64, vertical: bool) -> Vec<RecordedEvent> {
        let mut eventos = Vec::new();
        let mut t = t0;
        let total = 5 * 16;
        for indice in 0..total {
            let pasada = indice / 16;
            let paso = indice % 16;
            let fraccion = f64::from(paso) / 15.0;
            let avance = if pasada % 2 == 0 {
                300.0 + 1000.0 * fraccion
            } else {
                1300.0 - 1000.0 * fraccion
            };
            // Desvío monótono (sin vaivenes) más un temblor pequeño.
            let progreso = f64::from(indice) / f64::from(total - 1);
            let banda = 350.0 + 260.0 * progreso + 20.0 * (f64::from(indice) * 1.7).sin();
            let (x, y) = if vertical {
                (banda, avance)
            } else {
                (avance, banda)
            };
            eventos.push(movimiento(t, x, y));
            t += 16;
        }
        eventos
    }

    #[test]
    fn un_zigzag_horizontal_ancho_se_reconoce() {
        let acciones = analizar(&zigzag_ancho(0, false));
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Zigzag);
        assert_eq!(acciones[0].orientacion, Some(Orientacion::Horizontal));
        assert!(acciones[0].pistas.reversiones_x >= 3, "{acciones:#?}");
    }

    #[test]
    fn un_zigzag_vertical_ancho_se_reconoce() {
        let acciones = analizar(&zigzag_ancho(0, true));
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Zigzag);
        assert_eq!(acciones[0].orientacion, Some(Orientacion::Vertical));
        assert!(acciones[0].pistas.reversiones_y >= 3, "{acciones:#?}");
    }

    #[test]
    fn un_vaiven_en_diagonal_se_resuelve_por_su_eje_dominante() {
        // Vaivén sobre una diagonal: oscilan los dos ejes a la vez.
        let mut eventos = Vec::new();
        let mut t = 0;
        for pasada in 0..5 {
            let (desde, hasta) = if pasada % 2 == 0 {
                (300.0, 700.0)
            } else {
                (700.0, 300.0)
            };
            for paso in 0..=10 {
                let fraccion = paso as f64 / 10.0;
                let valor = desde + (hasta - desde) * fraccion;
                eventos.push(movimiento(t, valor, valor));
                t += 16;
            }
        }
        let acciones = analizar(&eventos);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Zigzag);
        // Sin orientación «diagonal»: se resuelve por el eje dominante.
        assert!(
            matches!(
                acciones[0].orientacion,
                Some(Orientacion::Horizontal | Orientacion::Vertical)
            ),
            "acciones: {acciones:#?}"
        );
    }

    /// Un traslado largo hasta el sitio del gesto no forma parte del vaivén: la
    /// región y el inicio tienen que ser los del zigzag, no los del viaje.
    #[test]
    fn un_traslado_largo_antes_del_zigzag_no_estira_la_region() {
        let mut eventos = Vec::new();
        let mut t = 0;
        // Traslado de 1200 px en línea recta, sin pausas: un solo trazo.
        for paso in 0..=60 {
            let x = 200.0 + 20.0 * f64::from(paso);
            eventos.push(movimiento(t, x, 400.0));
            t += 16;
        }
        let llegada = t;
        // Vaivén de 300 px ya en el sitio.
        for pasada in 0..4 {
            let (desde, hasta) = if pasada % 2 == 0 {
                (1400.0, 1700.0)
            } else {
                (1700.0, 1400.0)
            };
            for paso in 0..=10 {
                let fraccion = f64::from(paso) / 10.0;
                eventos.push(movimiento(t, desde + (hasta - desde) * fraccion, 430.0));
                t += 16;
            }
        }
        let acciones = analizar(&eventos);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(
            acciones[0].tipo,
            TipoAccion::Zigzag,
            "acciones: {acciones:#?}"
        );
        assert!(
            acciones[0].inicio_ms >= llegada,
            "la acción empieza en el traslado: {acciones:#?}"
        );
        assert!(
            acciones[0].region.ancho < 400.0,
            "la región se estira hasta el traslado: {acciones:#?}"
        );
    }

    #[test]
    fn un_trazo_recto_no_emite_acciones() {
        let eventos: Vec<RecordedEvent> = (0..=20)
            .map(|paso| movimiento(paso * 16, 100.0 + paso as f64 * 20.0, 300.0))
            .collect();
        assert!(analizar(&eventos).is_empty());
    }

    #[test]
    fn un_arrastre_en_diagonal_es_arrastre() {
        let mut eventos = vec![RecordedEvent::MouseDown {
            timestamp_ms: 0,
            x: 100.0,
            y: 100.0,
            button: MouseButton::Left,
        }];
        eventos.extend((1..=20).map(|paso| {
            movimiento(paso * 16, 100.0 + paso as f64 * 10.0, 100.0 + paso as f64 * 10.0)
        }));
        eventos.push(RecordedEvent::MouseUp {
            timestamp_ms: 400,
            x: 300.0,
            y: 300.0,
            button: MouseButton::Left,
            gesture: Gesture::Drag,
        });
        let acciones = analizar(&eventos);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Arrastre);
        assert_eq!(acciones[0].boton.as_deref(), Some("left"));
    }

    #[test]
    fn una_pulsacion_larga_sin_moverse_es_arrastre() {
        let eventos = [
            RecordedEvent::MouseDown {
                timestamp_ms: 1000,
                x: 200.0,
                y: 200.0,
                button: MouseButton::Left,
            },
            RecordedEvent::MouseUp {
                timestamp_ms: 1600,
                x: 200.0,
                y: 200.0,
                button: MouseButton::Left,
                gesture: Gesture::Click,
            },
        ];
        let acciones = analizar(&eventos);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Arrastre);
        assert_eq!(acciones[0].boton.as_deref(), Some("left"));
        // Sin recorrido, la región es la del punto pulsado.
        assert_eq!(acciones[0].region.ancho, 96.0, "acciones: {acciones:#?}");
    }

    #[test]
    fn una_pulsacion_justo_bajo_el_tope_sigue_siendo_clic() {
        let umbrales = Umbrales::default();
        let eventos = [
            RecordedEvent::MouseDown {
                timestamp_ms: 1000,
                x: 200.0,
                y: 200.0,
                button: MouseButton::Left,
            },
            RecordedEvent::MouseUp {
                timestamp_ms: 1000 + umbrales.clic_max_ms - 10,
                x: 200.0,
                y: 200.0,
                button: MouseButton::Left,
                gesture: Gesture::Click,
            },
        ];
        let acciones = analizar(&eventos);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Clic);
    }

    #[test]
    fn un_clic_suelto_es_clic() {
        let acciones = analizar(&pulsacion(1000, 200.0, 200.0));
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Clic);
        assert_eq!(acciones[0].boton.as_deref(), Some("left"));
    }

    #[test]
    fn dos_clics_seguidos_son_un_doble_clic() {
        let mut eventos = pulsacion(1000, 200.0, 200.0).to_vec();
        eventos.extend(pulsacion(1200, 201.0, 200.0));
        let acciones = analizar(&eventos);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::DobleClic);
    }

    #[test]
    fn las_acciones_salen_ordenadas_y_con_id_correlativo() {
        let mut eventos = pulsacion(2000, 200.0, 200.0).to_vec();
        eventos.extend(circulo(0, 2.0));
        let acciones = analizar(&eventos);
        assert_eq!(acciones.len(), 2, "acciones: {acciones:#?}");
        assert!(acciones[0].inicio_ms < acciones[1].inicio_ms);
        assert_eq!(acciones[0].id, 1);
        assert_eq!(acciones[1].id, 2);
    }

    #[test]
    fn analizar_archivo_escribe_el_json_junto_a_la_sesion() {
        let carpeta = std::env::temp_dir().join(format!(
            "registrador-gestos-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |transcurrido| transcurrido.as_nanos())
        ));
        std::fs::create_dir_all(&carpeta).unwrap();
        let sesion = carpeta.join("session_events.json");
        std::fs::write(
            &sesion,
            r#"{"version":1,"started_at_unix_ms":0,"duration_ms":2000,
                "capture_backend":"test","environment":[],
                "events":[
                  {"type":"mouse_down","timestamp_ms":1000,"x":200.0,"y":200.0,"button":"left"},
                  {"type":"mouse_up","timestamp_ms":1060,"x":200.0,"y":200.0,"button":"left","gesture":"click"},
                  {"type":"key_press","timestamp_ms":1100,"key":"A","modifiers":[]}
                ]}"#,
        )
        .unwrap();

        let (destino, acciones) = analizar_archivo(&sesion).unwrap();
        assert_eq!(destino, carpeta.join(ARCHIVO));
        assert_eq!(acciones.len(), 1);
        assert_eq!(acciones[0].tipo, TipoAccion::Clic);
        let texto = std::fs::read_to_string(&destino).unwrap();
        assert!(texto.contains("\"sesion\": \"session_events.json\""), "{texto}");
        assert!(texto.contains("\"tipo\": \"clic\""), "{texto}");
        std::fs::remove_dir_all(&carpeta).ok();
    }

    #[test]
    fn el_remuestreo_conserva_extremos_y_espaciado() {
        let puntos: Vec<Punto> = (0..=10)
            .map(|paso| Punto {
                t: paso * 16,
                x: paso as f64 * 3.0,
                y: 0.0,
            })
            .collect();
        let remuestreado = remuestrear(&puntos, 8.0);
        assert_eq!(remuestreado.first(), puntos.first());
        assert_eq!(remuestreado.last(), puntos.last());
        // Todos los tramos salvo el último (que cierra en el extremo real) van
        // separados por el paso pedido.
        let tramos = remuestreado.windows(2).count();
        for (indice, par) in remuestreado.windows(2).enumerate() {
            if indice + 1 == tramos {
                continue;
            }
            assert!((par[0].distancia(par[1]) - 8.0).abs() < 0.01, "{:?}", par);
        }
    }
}
