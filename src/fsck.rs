use std::collections::VecDeque;
use std::io;

use crate::fs::{
    bit_ocupado, liberar_bit, marcar_bit, Disco, Tipo, BLOQUE, OFFSET_BITMAP_INODOS,
    PTRS_INDIRECTO,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorVinculo {
    pub inodo: u32,
    pub registrado: u16,
    pub encontrado: u32,
}

#[derive(Clone, Debug)]
pub struct ReporteFsck {
    pub tabla_en_uso: Vec<u32>,
    pub tabla_libres: Vec<u32>,
    pub tabla_vinculos: Vec<u32>,
    pub bloques_faltantes: Vec<u32>,
    pub bloques_duplicados: Vec<(u32, u32)>,
    pub bloques_libres_en_uso: Vec<u32>,
    pub bloques_fuera_de_rango: Vec<(u32, u32)>,
    pub vinculos_erroneos: Vec<ErrorVinculo>,
    pub inodos_inconsistentes: Vec<String>,
}

impl ReporteFsck {
    pub fn es_consistente(&self) -> bool {
        self.bloques_faltantes.is_empty()
            && self.bloques_duplicados.is_empty()
            && self.bloques_libres_en_uso.is_empty()
            && self.bloques_fuera_de_rango.is_empty()
            && self.vinculos_erroneos.is_empty()
            && self.inodos_inconsistentes.is_empty()
    }

    pub fn imprimir(&self) {
        if self.es_consistente() {
            let usados = self.tabla_en_uso.iter().filter(|&&c| c > 0).count();
            let libres = self.tabla_libres.iter().filter(|&&c| c > 0).count();
            let activos = self.tabla_vinculos.iter().filter(|&&c| c > 0).count();
            println!(
                "fsck OK: bloques en uso={}, libres={}, inodos activos={}",
                usados, libres, activos
            );
            return;
        }

        println!("fsck encontro inconsistencias:");
        if !self.bloques_faltantes.is_empty() {
            println!("  Bloques faltantes: {:?}", self.bloques_faltantes);
        }
        if !self.bloques_duplicados.is_empty() {
            println!("  Bloques duplicados (bloque, refs): {:?}", self.bloques_duplicados);
        }
        if !self.bloques_libres_en_uso.is_empty() {
            println!("  Bloques en uso marcados libres: {:?}", self.bloques_libres_en_uso);
        }
        if !self.bloques_fuera_de_rango.is_empty() {
            println!("  Punteros fuera de rango: {:?}", self.bloques_fuera_de_rango);
        }
        for e in &self.vinculos_erroneos {
            println!(
                "  Vinculos erroneos en inodo {}: registrado={}, encontrado={}",
                e.inodo, e.registrado, e.encontrado
            );
        }
        for msg in &self.inodos_inconsistentes {
            println!("  Inconsistencia de inodo: {}", msg);
        }
    }
}

// Verifica bloques (dos tablas) y contadores de vinculos
pub fn ejecutar_fsck(disco: &mut Disco) -> io::Result<ReporteFsck> {
    let n_bloques = disco.sb.n_bloques as usize;
    let n_inodos = disco.sb.n_inodos as usize;
    let ini_datos = disco.sb.ini_datos;

    // Tabla 1: bloques usados segun los inodos activos
    let mut tabla_en_uso = vec![0u32; n_bloques];
    for b in 0..ini_datos as usize {
        tabla_en_uso[b] = 1;
    }

    let mut bloques_fuera_de_rango = Vec::new();
    let mut inodos = Vec::with_capacity(n_inodos);

    for i in 0..disco.sb.n_inodos {
        let inodo = disco.leer_inodo(i)?;
        inodos.push(inodo);

        if inodo.tipo == Tipo::Libre {
            continue;
        }

        for &b in &inodo.directos {
            if b != 0 {
                if b < ini_datos || b >= disco.sb.n_bloques {
                    bloques_fuera_de_rango.push((i, b));
                } else {
                    tabla_en_uso[b as usize] += 1;
                }
            }
        }

        if inodo.indirecto != 0 {
            let b_ind = inodo.indirecto;
            if b_ind < ini_datos || b_ind >= disco.sb.n_bloques {
                bloques_fuera_de_rango.push((i, b_ind));
            } else {
                tabla_en_uso[b_ind as usize] += 1;
                let mut buf_ind = [0u8; BLOQUE];
                disco.leer(b_ind, &mut buf_ind)?;
                for p in 0..PTRS_INDIRECTO {
                    let off = p * 4;
                    let b = u32::from_le_bytes(buf_ind[off..off + 4].try_into().unwrap());
                    if b != 0 {
                        if b < ini_datos || b >= disco.sb.n_bloques {
                            bloques_fuera_de_rango.push((i, b));
                        } else {
                            tabla_en_uso[b as usize] += 1;
                        }
                    }
                }
            }
        }
    }

    // Tabla 2: bloques libres segun el mapa de bits
    let mut bloque_bitmap = [0u8; BLOQUE];
    disco.leer(disco.sb.ini_bitmap, &mut bloque_bitmap)?;
    let bm_bloques = &bloque_bitmap[0..OFFSET_BITMAP_INODOS];
    let bm_inodos = &bloque_bitmap[OFFSET_BITMAP_INODOS..];

    let mut tabla_libres = vec![0u32; n_bloques];
    for b in 0..disco.sb.n_bloques {
        tabla_libres[b as usize] = if bit_ocupado(bm_bloques, b) { 0 } else { 1 };
    }

    // Cruzar ambas tablas de bloques
    let mut bloques_faltantes = Vec::new();
    let mut bloques_duplicados = Vec::new();
    let mut bloques_libres_en_uso = Vec::new();

    for b in ini_datos..disco.sb.n_bloques {
        let usado = tabla_en_uso[b as usize];
        let libre = tabla_libres[b as usize];
        if usado == 0 && libre == 0 {
            bloques_faltantes.push(b);
        }
        if usado > 1 {
            bloques_duplicados.push((b, usado));
        }
        if usado > 0 && libre > 0 {
            bloques_libres_en_uso.push(b);
        }
    }

    // Tabla de vinculos recorriendo el arbol de directorios desde la raiz
    let mut tabla_vinculos = vec![0u32; n_inodos];
    let mut visitados = vec![false; n_inodos];
    let mut cola = VecDeque::new();
    let mut inodos_inconsistentes = Vec::new();

    if inodos[0].tipo == Tipo::Directorio {
        visitados[0] = true;
        cola.push_back(0u32);
    } else {
        inodos_inconsistentes.push("El inodo raiz no es directorio".to_string());
    }

    while let Some(dir_id) = cola.pop_front() {
        let entradas = disco.listar_dir_inodo(dir_id)?;
        for (nombre, destino) in entradas {
            if destino >= disco.sb.n_inodos {
                inodos_inconsistentes.push(format!(
                    "Entrada '{}' apunta a inodo invalido {}",
                    nombre, destino
                ));
                continue;
            }
            tabla_vinculos[destino as usize] += 1;
            if !visitados[destino as usize] && inodos[destino as usize].tipo == Tipo::Directorio {
                visitados[destino as usize] = true;
                cola.push_back(destino);
            }
        }
    }

    // Comparar contadores de enlaces e inconsistencias del bitmap de inodos
    let mut vinculos_erroneos = Vec::new();

    for i in 0..disco.sb.n_inodos {
        let inodo = inodos[i as usize];
        let encontrado = tabla_vinculos[i as usize];
        let en_bitmap = bit_ocupado(bm_inodos, i);

        if inodo.tipo != Tipo::Libre {
            if encontrado != inodo.enlaces as u32 {
                vinculos_erroneos.push(ErrorVinculo {
                    inodo: i,
                    registrado: inodo.enlaces,
                    encontrado,
                });
            }
            if !en_bitmap {
                inodos_inconsistentes.push(format!("Inodo {} activo pero libre en bitmap", i));
            }
        } else {
            if en_bitmap {
                inodos_inconsistentes.push(format!("Inodo {} libre pero ocupado en bitmap", i));
            }
            if encontrado > 0 {
                inodos_inconsistentes.push(format!("Inodo {} libre pero referenciado", i));
            }
            if inodo.enlaces != 0 {
                vinculos_erroneos.push(ErrorVinculo {
                    inodo: i,
                    registrado: inodo.enlaces,
                    encontrado,
                });
            }
        }
    }

    Ok(ReporteFsck {
        tabla_en_uso,
        tabla_libres,
        tabla_vinculos,
        bloques_faltantes,
        bloques_duplicados,
        bloques_libres_en_uso,
        bloques_fuera_de_rango,
        vinculos_erroneos,
        inodos_inconsistentes,
    })
}

// Funciones para corromper el disco en pruebas de fsck
pub fn corromper_bloque_faltante(disco: &mut Disco, bloque: u32) -> io::Result<()> {
    let mut bm = [0u8; BLOQUE];
    disco.leer(disco.sb.ini_bitmap, &mut bm)?;
    marcar_bit(&mut bm[0..OFFSET_BITMAP_INODOS], bloque);
    disco.escribir(disco.sb.ini_bitmap, &bm)
}

pub fn corromper_bloque_duplicado(
    disco: &mut Disco,
    inodo_origen: u32,
    inodo_victima: u32,
) -> io::Result<u32> {
    let orig = disco.leer_inodo(inodo_origen)?;
    let mut vic = disco.leer_inodo(inodo_victima)?;
    let compartido = orig.directos[0];
    vic.directos[0] = compartido;
    disco.escribir_inodo(inodo_victima, &vic)?;
    Ok(compartido)
}

pub fn corromper_bloque_libre_en_uso(disco: &mut Disco, bloque: u32) -> io::Result<()> {
    let mut bm = [0u8; BLOQUE];
    disco.leer(disco.sb.ini_bitmap, &mut bm)?;
    liberar_bit(&mut bm[0..OFFSET_BITMAP_INODOS], bloque);
    disco.escribir(disco.sb.ini_bitmap, &bm)
}

pub fn corromper_enlaces(disco: &mut Disco, n_inodo: u32, enlaces_falsos: u16) -> io::Result<()> {
    let mut inodo = disco.leer_inodo(n_inodo)?;
    inodo.enlaces = enlaces_falsos;
    disco.escribir_inodo(n_inodo, &inodo)
}
