//! Reconocimiento de gestos sobre los eventos ya grabados.
//!
//! Entrada: los `RecordedEvent` de una sesión (o el `session_events.json` de una
//! sesión anterior). Salida: `acciones_detectadas.json` en la misma carpeta, con
//! los gestos reconocidos, su ventana temporal y la región de pantalla que
//! abarcan.
//!
//! Son **hechos geométricos, no intenciones**: un «recuadro» puede ser
//! seleccionar una zona o arrastrar un archivo, y un «clic» puede ser pulsar un
//! botón o señalar un texto. La intención la pondrá la capa que interprete la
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
    /// Radio en el que el puntero cuenta como quieto.
    pub quieto_radio_px: f64,
    /// Quietud mínima para emitir un «quieto».
    pub quieto_ms: u64,
    /// Tope de duración de una quietud (para no alargarla hasta el fin de sesión).
    pub quietud_tope_ms: u64,
    /// Tamaño de la región que se asocia a un clic o a un «quieto».
    pub radio_objetivo_px: f64,
    /// Paso del remuestreo del trazo por distancia.
    pub paso_muestreo_px: f64,
    /// Amplitud mínima de un vaivén para contarlo como reversión.
    pub reversion_amplitud_px: f64,
    /// Fracción del eje que debe recorrer un vaivén; crece con el tamaño del
    /// gesto para que el temblor de la mano no cuente como reversión.
    pub reversion_amplitud_relativa: f64,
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
    /// Lado mínimo de la caja de un recuadro.
    pub recuadro_lado_minimo_px: f64,
    /// Fracción de perímetro que el trazo debe recorrer para ser un recuadro.
    pub recuadro_cobertura: f64,
    /// Tolerancia al comprobar si el trazo pasa por un punto del perímetro.
    pub perimetro_tolerancia_px: f64,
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
            quieto_radio_px: 6.0,
            quieto_ms: 300,
            quietud_tope_ms: 5_000,
            radio_objetivo_px: 48.0,
            paso_muestreo_px: 8.0,
            reversion_amplitud_px: 12.0,
            reversion_amplitud_relativa: 0.10,
            reversiones_zigzag: 3,
            dominancia_eje: 1.5,
            zigzag_lado_minimo_px: 60.0,
            vueltas_circulo: 0.9,
            radio_consistencia: 1.8,
            circulo_cuadratura: 0.5,
            circulo_cierre: 0.6,
            recuadro_lado_minimo_px: 30.0,
            recuadro_cobertura: 0.6,
            perimetro_tolerancia_px: 12.0,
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
    Recuadro,
    Zigzag,
    Quieto,
    Clic,
    DobleClic,
    Arrastre,
}

impl TipoAccion {
    /// Nombre legible para terminal e interfaz.
    pub fn etiqueta(self) -> &'static str {
        match self {
            Self::Circulo => "círculo",
            Self::Recuadro => "recuadro",
            Self::Zigzag => "zigzag",
            Self::Quieto => "quieto",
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
    /// Vaivén en las dos direcciones a la vez: ni horizontal ni vertical.
    Diagonal,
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
    /// Fracción del perímetro de la caja que el trazo recorre (0..1).
    pub cobertura_perimetro: f64,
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

/// Pantallas del escritorio actual; vacío si la plataforma no las expone.
#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
pub fn pantallas_actuales() -> Vec<Pantalla> {
    Vec::new()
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
    /// Duración de la sesión: cota de la última quietud.
    fin_ms: u64,
}

impl Huella {
    fn desde_eventos(eventos: &[RecordedEvent], fin_ms: u64) -> Self {
        let mut huella = Self {
            fin_ms,
            ..Self::default()
        };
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

    /// Tramos con el puntero parado (candidatos a «quieto»).
    fn quietudes(&self, umbrales: &Umbrales) -> Vec<(Punto, u64)> {
        let mut salida = Vec::new();
        let mut indice = 0;
        while indice < self.puntos.len() {
            let ancla = self.puntos[indice];
            let mut siguiente = indice + 1;
            while siguiente < self.puntos.len()
                && self.puntos[siguiente].distancia(ancla) <= umbrales.quieto_radio_px
            {
                siguiente += 1;
            }
            // La quietud necesita un final observado: que el puntero se mueva o
            // que algo la interrumpa. Un tramo abierto al final del archivo es un
            // artefacto del cierre de la grabación, no un gesto.
            let fin_observado = match self.puntos.get(siguiente) {
                Some(punto) => Some(punto.t),
                None => self
                    .cortes
                    .iter()
                    .find(|corte| **corte > ancla.t && **corte <= self.fin_ms.max(ancla.t))
                    .copied(),
            };
            indice = siguiente.max(indice + 1);
            let Some(mut fin) = fin_observado else {
                continue;
            };
            if let Some(corte) = self
                .cortes
                .iter()
                .find(|corte| **corte > ancla.t && **corte <= fin)
            {
                fin = *corte;
            }
            fin = fin.min(ancla.t + umbrales.quietud_tope_ms);
            if fin.saturating_sub(ancla.t) >= umbrales.quieto_ms {
                salida.push((ancla, fin));
            }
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
    duracion_ms: u64,
    pantallas: &[Pantalla],
    umbrales: &Umbrales,
) -> Vec<Accion> {
    let huella = Huella::desde_eventos(eventos, duracion_ms);
    let mut acciones = detectar_huella(&huella, umbrales);
    situar_en_pantallas(&mut acciones, pantallas);
    acciones
}

fn detectar_huella(huella: &Huella, umbrales: &Umbrales) -> Vec<Accion> {
    let mut acciones: Vec<Accion> = Vec::new();

    // Formas descritas con el puntero (con o sin botón pulsado).
    for trazo in huella.trazos(umbrales) {
        if let Some(accion) = clasificar_forma(&trazo, umbrales) {
            acciones.push(accion);
        }
    }

    // Quietudes: el puntero parado señalando algo.
    for (ancla, fin) in huella.quietudes(umbrales) {
        let ventana = (ancla.t, fin);
        if acciones
            .iter()
            .any(|accion| solapan(ventana, (accion.inicio_ms, accion.fin_ms)))
        {
            continue;
        }
        // Pararse donde acaba de terminar un gesto (el final del círculo, del
        // zigzag…) no es una pausa propia: es la cola del propio gesto.
        let cola_de_gesto = acciones.iter().any(|accion| {
            let dentro = ancla.x >= accion.region.x
                && ancla.x <= accion.region.x + accion.region.ancho
                && ancla.y >= accion.region.y
                && ancla.y <= accion.region.y + accion.region.alto;
            dentro
                && ancla.t >= accion.fin_ms
                && ancla.t - accion.fin_ms <= umbrales.pausa_ms
        });
        if cola_de_gesto {
            continue;
        }
        let duracion = fin.saturating_sub(ancla.t);
        acciones.push(Accion {
            id: 0,
            tipo: TipoAccion::Quieto,
            inicio_ms: ancla.t,
            fin_ms: fin,
            duracion_ms: duracion,
            region: Caja::centrada((ancla.x, ancla.y), umbrales.radio_objetivo_px * 2.0)
                .expandida(0.0),
            boton: None,
            orientacion: None,
            pantalla: None,
            recorte: None,
            confianza: round2((duracion as f64 / 900.0).clamp(0.5, 0.95)),
            pistas: Pistas {
                puntos: 1,
                duracion_ms: duracion,
                recorrido_px: 0.0,
                reversiones_x: 0,
                reversiones_y: 0,
                vueltas: 0.0,
                cobertura_perimetro: 0.0,
                cierre_relativo: 0.0,
            },
        });
    }

    // Clics y arrastres, salvo los que ya forman parte de una forma.
    acciones.extend(acciones_de_pulsaciones(huella, &acciones, umbrales));

    acciones.sort_by_key(|accion| (accion.inicio_ms, accion.fin_ms));
    for (indice, accion) in acciones.iter_mut().enumerate() {
        accion.id = indice as u32 + 1;
    }
    acciones
}

/// Dos ventanas temporales se solapan si comparten algún instante.
fn solapan(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 < b.1 && b.0 < a.1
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

/// Reversiones de dirección a lo largo de un eje, con amplitud mínima para no
/// contar el temblor del pulso.
fn contar_reversiones(serie: &[f64], amplitud: f64) -> u32 {
    let mut reversiones = 0;
    let mut direccion = 0.0f64;
    let mut extremo = serie.first().copied().unwrap_or(0.0);
    for &valor in serie.iter().skip(1) {
        let delta = valor - extremo;
        if direccion == 0.0 {
            if delta.abs() >= amplitud {
                direccion = delta.signum();
                extremo = valor;
            }
        } else if delta * direccion < 0.0 {
            if delta.abs() >= amplitud {
                reversiones += 1;
                direccion = -direccion;
                extremo = valor;
            }
        } else {
            extremo = valor;
        }
    }
    reversiones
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

/// Vueltas completas que da el trazo (suma del giro absoluto / una vuelta).
fn vueltas(remuestreado: &[Punto]) -> f64 {
    if remuestreado.len() < 4 {
        return 0.0;
    }
    let salto = 3.min(remuestreado.len() - 1);
    let mut anterior: Option<f64> = None;
    let mut total = 0.0;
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
        }
        anterior = Some(angulo);
    }
    total.abs() / TAU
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

/// Fracción del perímetro de la caja por la que pasa el trazo. Un arrastre en
/// diagonal solo toca las esquinas; un recuadro dibujado, casi todo el borde.
fn cobertura_perimetro(remuestreado: &[Punto], caja: &Caja, umbrales: &Umbrales) -> f64 {
    let (x0, y0) = (caja.x, caja.y);
    let (x1, y1) = (caja.x + caja.ancho, caja.y + caja.alto);
    let lados = [(x0, y0, x1, y0), (x1, y0, x1, y1), (x1, y1, x0, y1), (x0, y1, x0, y0)];
    let mut muestras = Vec::new();
    for (ax, ay, bx, by) in lados {
        let largo = (bx - ax).hypot(by - ay);
        let divisiones = (largo / umbrales.paso_muestreo_px).ceil().max(1.0) as usize;
        for division in 0..divisiones {
            let fraccion = division as f64 / divisiones as f64;
            muestras.push((ax + (bx - ax) * fraccion, ay + (by - ay) * fraccion));
        }
    }
    if muestras.is_empty() {
        return 0.0;
    }
    let tolerancia = umbrales.perimetro_tolerancia_px;
    let cubiertas = muestras
        .iter()
        .filter(|(x, y)| {
            remuestreado
                .iter()
                .any(|punto| (punto.x - x).hypot(punto.y - y) <= tolerancia)
        })
        .count();
    cubiertas as f64 / muestras.len() as f64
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

/// Clasifica un trazo como zigzag, recuadro o círculo. Lo que no encaja no se
/// emite: es preferible no inventar acciones.
fn clasificar_forma(puntos: &[Punto], umbrales: &Umbrales) -> Option<Accion> {
    if puntos.len() < 4 {
        return None;
    }
    let largo = recorrido(puntos);
    if largo < umbrales.recorrido_minimo_px {
        return None;
    }
    let remuestreado = remuestrear(puntos, umbrales.paso_muestreo_px);
    if remuestreado.len() < 4 {
        return None;
    }
    let caja = Caja::desde_puntos(&remuestreado);
    let ejes = analizar_ejes(&remuestreado, umbrales);
    let cobertura = cobertura_perimetro(&remuestreado, &caja, umbrales);
    let giros = vueltas(&remuestreado);
    let cierre = cierre_relativo(&remuestreado);

    let inicio = puntos.first()?.t;
    let fin = puntos.last()?.t;
    let pistas = Pistas {
        puntos: puntos.len(),
        duracion_ms: fin.saturating_sub(inicio),
        recorrido_px: round2(largo),
        reversiones_x: ejes.reversiones_x,
        reversiones_y: ejes.reversiones_y,
        vueltas: round2(giros),
        cobertura_perimetro: round2(cobertura),
        cierre_relativo: round2(cierre),
    };
    let region = caja.expandida(MARGEN_REGION_PX);
    let minimas = f64::from(umbrales.reversiones_zigzag);

    // 1) Recuadro: el trazo rodea el perímetro de su caja (y un vaivén no lo
    // hace, así que no hay confusión con él).
    let es_recuadro = caja.ancho >= umbrales.recuadro_lado_minimo_px
        && caja.alto >= umbrales.recuadro_lado_minimo_px
        && cobertura >= umbrales.recuadro_cobertura;
    if es_recuadro {
        let exceso = (cobertura - umbrales.recuadro_cobertura) / (1.0 - umbrales.recuadro_cobertura);
        return Some(Accion {
            id: 0,
            tipo: TipoAccion::Recuadro,
            inicio_ms: inicio,
            fin_ms: fin,
            duracion_ms: fin.saturating_sub(inicio),
            region,
            boton: None,
            orientacion: None,
            pantalla: None,
            recorte: None,
            confianza: round2(0.5 + 0.45 * exceso.clamp(0.0, 1.0)),
            pistas,
        });
    }

    // 2) Círculo: caja cuadrada, radio estable y trazo cerrado.
    let es_circulo = ejes.cuadratura() >= umbrales.circulo_cuadratura
        && giros >= umbrales.vueltas_circulo
        && ratio_radial(&remuestreado) <= umbrales.radio_consistencia
        && cierre <= umbrales.circulo_cierre;
    if es_circulo {
        let exceso = (giros - umbrales.vueltas_circulo).clamp(0.0, 1.0);
        return Some(Accion {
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
            confianza: round2(0.6 + 0.35 * exceso),
            pistas,
        });
    }

    // 3) Vaivén: subrayar o repasar una línea. Va el último porque un círculo
    // también oscila en los dos ejes y se reconocería como zigzag.
    if ejes.ancho.max(ejes.alto) >= umbrales.zigzag_lado_minimo_px
        && (f64::from(ejes.reversiones_x) >= minimas || f64::from(ejes.reversiones_y) >= minimas)
    {
        let rx = f64::from(ejes.reversiones_x);
        let ry = f64::from(ejes.reversiones_y);
        let orientacion = if rx >= minimas && rx >= umbrales.dominancia_eje * ry {
            Orientacion::Horizontal
        } else if ry >= minimas && ry >= umbrales.dominancia_eje * rx {
            Orientacion::Vertical
        } else {
            Orientacion::Diagonal
        };
        let dominantes = rx.max(ry) / minimas;
        return Some(Accion {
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
            confianza: round2((0.6 + 0.35 * (dominantes - 1.0)).clamp(0.6, 0.95)),
            pistas,
        });
    }

    None
}

/// Clic, doble clic y arrastre a partir de las pulsaciones de botón.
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
        if corta
            && let Some(siguiente) = libres.get(indice + 1)
            && siguiente.boton == actual.boton
            && siguiente
                .inicio
                .saturating_sub(actual.fin)
                <= umbrales.doble_clic_ms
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
                confianza: 0.95,
                pistas: Pistas {
                    puntos: 2,
                    duracion_ms: ventana.1.saturating_sub(ventana.0),
                    recorrido_px: 0.0,
                    reversiones_x: 0,
                    reversiones_y: 0,
                    vueltas: 0.0,
                    cobertura_perimetro: 0.0,
                    cierre_relativo: 0.0,
                },
            });
            indice += 2;
            continue;
        }

        let tipo = if corta {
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
            confianza: if corta { 0.9 } else { 0.85 },
            pistas: Pistas {
                puntos: 2,
                duracion_ms: actual.fin.saturating_sub(actual.inicio),
                recorrido_px: round2(actual.distancia()),
                reversiones_x: 0,
                reversiones_y: 0,
                vueltas: 0.0,
                cobertura_perimetro: 0.0,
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
    duracion_ms: u64,
    offset_video_ms: u64,
) -> Result<(PathBuf, usize), String> {
    let umbrales = Umbrales::default();
    let pantallas = pantallas_actuales();
    let mut acciones = detectar(eventos, duracion_ms, &pantallas, &umbrales);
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

/// Recorta del MP4 una miniatura por acción y la guarda en `acciones/<id>.png`.
/// Los fallos se devuelven como avisos: una miniatura que no sale no debe
/// estropear el guardado de la sesión.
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
    for accion in acciones.iter_mut() {
        match recortar_una(&ffmpeg, &video, &carpeta, accion, origen, escala) {
            Ok(ruta) => accion.recorte = Some(ruta),
            Err(aviso) => avisos.push(format!("acción {}: {aviso}", accion.id)),
        }
    }
    avisos
}

fn recortar_una(
    ffmpeg: &Path,
    video: &Video,
    carpeta: &Path,
    accion: &Accion,
    origen: (f64, f64),
    escala: (f64, f64),
) -> Result<String, String> {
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
    let segundos = accion.inicio_ms.saturating_sub(video.offset_ms) as f64 / 1000.0;
    let nombre = format!("{}.png", accion.id);
    let destino = carpeta.join(&nombre);
    let filtro = format!(
        "crop={}:{}:{:.0}:{:.0}",
        recorte_ancho as i64, recorte_alto as i64, izquierda, arriba
    );
    let salida = std::process::Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error"])
        .arg("-ss")
        .arg(format!("{segundos:.3}"))
        .arg("-i")
        .arg(&video.ruta)
        .args(["-frames:v", "1", "-vf"])
        .arg(&filtro)
        .arg("-y")
        .arg(&destino)
        .output()
        .map_err(|error| format!("no se pudo lanzar ffmpeg: {error}"))?;
    if !salida.status.success() || !destino.is_file() {
        let detalle = String::from_utf8_lossy(&salida.stderr);
        let cola = detalle
            .lines()
            .rev()
            .find(|linea| !linea.trim().is_empty())
            .unwrap_or("ffmpeg no dejó imagen")
            .trim()
            .to_owned();
        std::fs::remove_file(&destino).ok();
        return Err(cola);
    }
    Ok(format!("{CARPETA_RECORTES}/{nombre}"))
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
    duration_ms: u64,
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
        let mut huella = Huella {
            fin_ms: self.duration_ms,
            ..Huella::default()
        };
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

    fn analizar(eventos: &[RecordedEvent], duracion_ms: u64) -> Vec<Accion> {
        detectar(eventos, duracion_ms, &[], &Umbrales::default())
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

    /// Rectángulo dibujado: 200x120 recorriendo los cuatro lados.
    fn recuadro(t0: u64) -> Vec<RecordedEvent> {
        let esquinas = [
            (100.0, 100.0),
            (300.0, 100.0),
            (300.0, 220.0),
            (100.0, 220.0),
            (100.0, 100.0),
        ];
        let mut eventos = Vec::new();
        let mut t = t0;
        for lado in esquinas.windows(2) {
            for paso in 0..=20 {
                let fraccion = paso as f64 / 20.0;
                eventos.push(movimiento(
                    t,
                    lado[0].0 + (lado[1].0 - lado[0].0) * fraccion,
                    lado[0].1 + (lado[1].1 - lado[0].1) * fraccion,
                ));
                t += 16;
            }
        }
        eventos
    }

    #[test]
    fn un_circulo_con_dos_vueltas_se_reconoce() {
        let acciones = analizar(&circulo(0, 2.0), 4000);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Circulo);
        assert!(acciones[0].pistas.vueltas >= 1.8, "vueltas: {acciones:#?}");
        assert_eq!(acciones[0].id, 1);
    }

    #[test]
    fn un_zigzag_horizontal_se_reconoce_como_subrayado() {
        let acciones = analizar(&zigzag_horizontal(0), 1000);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Zigzag);
        assert_eq!(acciones[0].orientacion, Some(Orientacion::Horizontal));
        assert!(acciones[0].pistas.reversiones_x >= 3, "{acciones:#?}");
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
        let acciones = analizar(&zigzag_ancho(0, false), 2000);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Zigzag);
        assert_eq!(acciones[0].orientacion, Some(Orientacion::Horizontal));
        assert!(acciones[0].pistas.reversiones_x >= 3, "{acciones:#?}");
    }

    #[test]
    fn un_zigzag_vertical_ancho_se_reconoce() {
        let acciones = analizar(&zigzag_ancho(0, true), 2000);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Zigzag);
        assert_eq!(acciones[0].orientacion, Some(Orientacion::Vertical));
        assert!(acciones[0].pistas.reversiones_y >= 3, "{acciones:#?}");
    }

    #[test]
    fn un_vaiven_en_diagonal_es_zigzag_diagonal() {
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
        let acciones = analizar(&eventos, 1500);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Zigzag);
        assert_eq!(acciones[0].orientacion, Some(Orientacion::Diagonal));
    }

    #[test]
    fn un_recuadro_dibujado_no_es_un_zigzag_ni_un_arrastre() {
        let acciones = analizar(&recuadro(0), 2000);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Recuadro);
        assert!(acciones[0].pistas.cobertura_perimetro >= 0.6, "{acciones:#?}");
    }

    #[test]
    fn un_trazo_recto_no_emite_acciones() {
        let eventos: Vec<RecordedEvent> = (0..=20)
            .map(|paso| movimiento(paso * 16, 100.0 + paso as f64 * 20.0, 300.0))
            .collect();
        assert!(analizar(&eventos, 400).is_empty());
    }

    #[test]
    fn un_arrastre_en_diagonal_es_arrastre_y_no_recuadro() {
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
        let acciones = analizar(&eventos, 1000);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Arrastre);
        assert_eq!(acciones[0].boton.as_deref(), Some("left"));
    }

    #[test]
    fn el_puntero_quieto_un_rato_deja_un_quieto() {
        let mut eventos: Vec<RecordedEvent> = (0..=5)
            .map(|indice| movimiento(indice * 250, 640.0, 480.0))
            .collect();
        eventos.push(movimiento(1500, 900.0, 700.0));
        let acciones = analizar(&eventos, 2000);
        let quietos: Vec<&Accion> = acciones
            .iter()
            .filter(|accion| accion.tipo == TipoAccion::Quieto)
            .collect();
        assert_eq!(quietos.len(), 1, "acciones: {acciones:#?}");
        assert!(quietos[0].duracion_ms >= 1000, "{acciones:#?}");
    }

    #[test]
    fn un_clic_suelto_es_clic() {
        let acciones = analizar(&pulsacion(1000, 200.0, 200.0), 2000);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::Clic);
        assert_eq!(acciones[0].boton.as_deref(), Some("left"));
    }

    #[test]
    fn dos_clics_seguidos_son_un_doble_clic() {
        let mut eventos = pulsacion(1000, 200.0, 200.0).to_vec();
        eventos.extend(pulsacion(1200, 201.0, 200.0));
        let acciones = analizar(&eventos, 3000);
        assert_eq!(acciones.len(), 1, "acciones: {acciones:#?}");
        assert_eq!(acciones[0].tipo, TipoAccion::DobleClic);
    }

    #[test]
    fn las_acciones_salen_ordenadas_y_con_id_correlativo() {
        let mut eventos = pulsacion(2000, 200.0, 200.0).to_vec();
        eventos.extend(circulo(0, 2.0));
        let acciones = analizar(&eventos, 4000);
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
