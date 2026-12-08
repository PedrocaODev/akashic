class_name BaseEnemy
extends Node2D


func attack(target: Player) -> void:
	target.take_hit(5)
